//! Compact Arke-style Arena memory index with parallel SIMD lowercase byte pool.
//!
//! Stores all file/directory basenames in a single contiguous UTF-8 `String` arena
//! plus an equal-length ASCII-lowercased byte pool (`lower_arena: Vec<u8>`) so
//! SIMD `memchr::memmem` searches run with **zero heap allocations**.
//! Full paths are reconstructed on-demand only for the top-K winning results.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Coarse file category used for UI icon styling and badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FileKind {
    Folder = 0,
    Excel = 1,
    Word = 2,
    Pdf = 3,
    Code = 4,
    Markdown = 5,
    Image = 6,
    Archive = 7,
    Media = 8,
    Executable = 9,
    Other = 10,
}

impl FileKind {
    pub fn from_name_and_dir(name: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Folder;
        }
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "xlsx" | "xls" | "xlsm" | "xlsb" | "ods" | "csv" => Self::Excel,
            "docx" | "doc" | "rtf" | "odt" => Self::Word,
            "pdf" => Self::Pdf,
            "md" | "markdown" | "mdx" | "txt" | "log" => Self::Markdown,
            "rs" | "ts" | "tsx" | "js" | "jsx" | "py" | "go" | "c" | "cpp" | "h" | "hpp"
            | "java" | "cs" | "json" | "toml" | "yaml" | "yml" | "xml" | "html" | "css"
            | "scss" | "sql" | "sh" | "ps1" | "bat" | "cmd" | "ini" | "cfg" => Self::Code,
            "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif" | "svg" | "ico" => Self::Image,
            "zip" | "7z" | "rar" | "tar" | "gz" | "xz" => Self::Archive,
            "mp4" | "mkv" | "avi" | "mov" | "mp3" | "wav" | "flac" | "ogg" => Self::Media,
            "exe" | "msi" | "lnk" | "dll" => Self::Executable,
            _ => Self::Other,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Folder,
            1 => Self::Excel,
            2 => Self::Word,
            3 => Self::Pdf,
            4 => Self::Code,
            5 => Self::Markdown,
            6 => Self::Image,
            7 => Self::Archive,
            8 => Self::Media,
            9 => Self::Executable,
            _ => Self::Other,
        }
    }

    /// Short icon badge text for GPUI rendering.
    pub fn badge_text(self) -> &'static str {
        match self {
            Self::Folder => "📁",
            Self::Excel => "X",
            Self::Word => "W",
            Self::Pdf => "PDF",
            Self::Code => "</>",
            Self::Markdown => "MD",
            Self::Image => "IMG",
            Self::Archive => "ZIP",
            Self::Media => "▶",
            Self::Executable => "EXE",
            Self::Other => "F",
        }
    }

    /// Accent RGB hex color for icon badge styling.
    pub fn accent_color(self) -> u32 {
        match self {
            Self::Folder => 0x4F8CFF,
            Self::Excel => 0x22C55E,
            Self::Word => 0x3B82F6,
            Self::Pdf => 0xEF4444,
            Self::Code => 0x38BDF8,
            Self::Markdown => 0x949BA8,
            Self::Image => 0xF59E0B,
            Self::Archive => 0xA855F7,
            Self::Media => 0xEC4899,
            Self::Executable => 0x06B6D4,
            Self::Other => 0x64748B,
        }
    }

    /// Type pill label displayed on the right side of each list row (Artboard 06).
    pub fn pill_label(self) -> &'static str {
        match self {
            Self::Folder => "文件夹",
            _ => "文件",
        }
    }
}

/// Sentinel parent ID indicating a root node (e.g. `C:\` or `F:\Projects`).
pub const NO_PARENT: u32 = u32::MAX;

const FLAG_IS_DIR: u16 = 1 << 0;
const FLAG_DELETED: u16 = 1 << 1;
const FLAG_KIND_SHIFT: u16 = 2;
const FLAG_KIND_MASK: u16 = 0x0F << FLAG_KIND_SHIFT;
const FLAG_HAS_NON_ASCII: u16 = 1 << 6;

/// Compact 32-byte file metadata node.
#[derive(Debug, Clone, Copy)]
pub struct FileNode {
    pub parent: u32,
    pub name_offset: u32,
    pub name_len: u16,
    pub flags: u16,
    pub size: u64,
    pub modified_secs: u64,
}

impl FileNode {
    #[inline]
    pub fn is_dir(&self) -> bool {
        (self.flags & FLAG_IS_DIR) != 0
    }

    #[inline]
    pub fn is_deleted(&self) -> bool {
        (self.flags & FLAG_DELETED) != 0
    }

    #[inline]
    pub fn has_non_ascii(&self) -> bool {
        (self.flags & FLAG_HAS_NON_ASCII) != 0
    }

    #[inline]
    pub fn kind(&self) -> FileKind {
        FileKind::from_u8(((self.flags & FLAG_KIND_MASK) >> FLAG_KIND_SHIFT) as u8)
    }

    #[inline]
    fn make_flags(is_dir: bool, kind: FileKind, has_non_ascii: bool) -> u16 {
        let dir_bit = if is_dir { FLAG_IS_DIR } else { 0 };
        let non_ascii_bit = if has_non_ascii { FLAG_HAS_NON_ASCII } else { 0 };
        dir_bit | (((kind as u16) & 0x0F) << FLAG_KIND_SHIFT) | non_ascii_bit
    }
}

/// Compact Arena-backed file index with an equal-length ASCII-lowercased byte pool
/// for zero-allocation SIMD substring matching.
#[derive(Debug, Default)]
pub struct ArenaIndex {
    name_arena: String,
    /// Exact byte-for-byte mirror of `name_arena` with ASCII `A..=Z` lowered to `a..=z`.
    lower_arena: Vec<u8>,
    nodes: Vec<FileNode>,
    /// Lowercased normalized directory path -> node ID (only directories are hashed to save memory).
    dir_path_to_id: HashMap<String, u32>,
    active_count: usize,
}

impl ArenaIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(estimated_nodes: usize) -> Self {
        let arena_bytes = estimated_nodes.saturating_mul(22);
        Self {
            name_arena: String::with_capacity(arena_bytes),
            lower_arena: Vec::with_capacity(arena_bytes),
            nodes: Vec::with_capacity(estimated_nodes),
            dir_path_to_id: HashMap::with_capacity(estimated_nodes / 8),
            active_count: 0,
        }
    }

    /// Number of non-deleted entries currently indexed.
    #[inline]
    pub fn len(&self) -> usize {
        self.active_count
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.active_count == 0
    }

    /// Raw node slice for linear / parallel SIMD search scans.
    #[inline]
    pub fn nodes(&self) -> &[FileNode] {
        &self.nodes
    }

    /// Return the original-case basename slice for a node from the contiguous arena.
    #[inline]
    pub fn node_name(&self, node: &FileNode) -> &str {
        let start = node.name_offset as usize;
        let end = start + node.name_len as usize;
        self.name_arena.get(start..end).unwrap_or("")
    }

    /// Return the pre-lowercased UTF-8 bytes for zero-allocation SIMD `memchr::memmem` search.
    #[inline]
    pub fn node_name_lower_bytes(&self, node: &FileNode) -> &[u8] {
        let start = node.name_offset as usize;
        let end = start + node.name_len as usize;
        self.lower_arena.get(start..end).unwrap_or(&[])
    }

    /// Push a raw node directly into the arena (used by high-speed MFT / jwalk builders).
    #[inline]
    pub fn push_node(
        &mut self,
        parent: u32,
        name: &str,
        is_dir: bool,
        size: u64,
        modified_secs: u64,
    ) -> u32 {
        let name_offset = self.name_arena.len() as u32;
        let truncated = if name.len() > u16::MAX as usize {
            let mut end = u16::MAX as usize;
            while end > 0 && !name.is_char_boundary(end) {
                end -= 1;
            }
            &name[..end]
        } else {
            name
        };

        self.name_arena.push_str(truncated);
        let mut has_non_ascii = false;
        self.lower_arena.reserve(truncated.len());
        for &b in truncated.as_bytes() {
            if b >= 0x80 {
                has_non_ascii = true;
                self.lower_arena.push(b);
            } else {
                self.lower_arena.push(b.to_ascii_lowercase());
            }
        }

        let name_len = truncated.len() as u16;
        let kind = FileKind::from_name_and_dir(truncated, is_dir);

        let id = self.nodes.len() as u32;
        self.nodes.push(FileNode {
            parent,
            name_offset,
            name_len,
            flags: FileNode::make_flags(is_dir, kind, has_non_ascii),
            size,
            modified_secs,
        });
        self.active_count += 1;
        id
    }

    /// Merge another independently built `ArenaIndex` (e.g. from a parallel volume MFT worker)
    /// into `self` with linear memcpy and zero re-hashing of filenames.
    pub fn merge_from(&mut self, other: ArenaIndex) {
        if other.nodes.is_empty() {
            return;
        }
        let node_base = self.nodes.len() as u32;
        let name_base = self.name_arena.len() as u32;

        self.name_arena.push_str(&other.name_arena);
        self.lower_arena.extend_from_slice(&other.lower_arena);
        self.nodes.reserve(other.nodes.len());
        for mut n in other.nodes {
            if n.parent != NO_PARENT {
                n.parent += node_base;
            }
            n.name_offset += name_base;
            self.nodes.push(n);
        }
        self.dir_path_to_id.reserve(other.dir_path_to_id.len());
        for (k, v) in other.dir_path_to_id {
            self.dir_path_to_id.insert(k, v + node_base);
        }
        self.active_count += other.active_count;
    }

    /// Register a directory path -> node ID mapping (normalized lowercased).
    pub fn register_dir_path(&mut self, path: &Path, node_id: u32) {
        self.dir_path_to_id.insert(normalize_path_key(path), node_id);
    }

    /// Look up a directory node ID by path.
    pub fn find_dir_id(&self, path: &Path) -> Option<u32> {
        self.dir_path_to_id.get(&normalize_path_key(path)).copied()
    }

    /// Ensure all ancestor directories of `dir_path` exist in the index and return its node ID.
    pub fn ensure_dir_chain(&mut self, dir_path: &Path) -> u32 {
        let key = normalize_path_key(dir_path);
        if let Some(&id) = self.dir_path_to_id.get(&key) {
            if !self.nodes[id as usize].is_deleted() {
                return id;
            }
        }

        let parent_id = match dir_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() && parent != dir_path => {
                self.ensure_dir_chain(parent)
            }
            _ => NO_PARENT,
        };

        let name = dir_path
            .file_name()
            .and_then(|s| s.to_str())
            .map(String::from)
            .unwrap_or_else(|| {
                let s = dir_path.to_string_lossy();
                s.trim_end_matches(['\\', '/']).to_string()
            });

        let id = self.push_node(parent_id, &name, true, 0, 0);
        self.dir_path_to_id.insert(key, id);
        id
    }

    /// Insert or update a single path (used by `notify` / incremental updates and tests).
    pub fn upsert_path(&mut self, path: &Path, is_dir: bool, size: u64, modified_secs: u64) -> u32 {
        if is_dir {
            let key = normalize_path_key(path);
            if let Some(&existing_id) = self.dir_path_to_id.get(&key) {
                let node = &mut self.nodes[existing_id as usize];
                if node.is_deleted() {
                    node.flags &= !FLAG_DELETED;
                    self.active_count += 1;
                }
                node.modified_secs = modified_secs;
                return existing_id;
            }
            let id = self.ensure_dir_chain(path);
            self.nodes[id as usize].modified_secs = modified_secs;
            return id;
        }

        let parent_id = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => self.ensure_dir_chain(parent),
            _ => NO_PARENT,
        };
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if name.is_empty() {
            return parent_id;
        }

        for (idx, node) in self.nodes.iter().enumerate() {
            if node.parent == parent_id
                && !node.is_dir()
                && self.node_name(node).eq_ignore_ascii_case(name)
            {
                let was_deleted = node.is_deleted();
                let n = &mut self.nodes[idx];
                n.flags &= !FLAG_DELETED;
                n.size = size;
                n.modified_secs = modified_secs;
                if was_deleted {
                    self.active_count += 1;
                }
                return idx as u32;
            }
        }

        self.push_node(parent_id, name, false, size, modified_secs)
    }

    /// Soft-delete a file or directory path from the index.
    pub fn remove_path(&mut self, path: &Path) -> bool {
        let key = normalize_path_key(path);
        if let Some(dir_id) = self.dir_path_to_id.remove(&key) {
            if !self.nodes[dir_id as usize].is_deleted() {
                self.nodes[dir_id as usize].flags |= FLAG_DELETED;
                self.active_count = self.active_count.saturating_sub(1);
                return true;
            }
            return false;
        }

        let Some(parent) = path.parent() else {
            return false;
        };
        let Some(parent_id) = self.find_dir_id(parent) else {
            return false;
        };
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            return false;
        };

        for idx in 0..self.nodes.len() {
            let node = self.nodes[idx];
            if !node.is_deleted()
                && node.parent == parent_id
                && self.node_name(&node).eq_ignore_ascii_case(name)
            {
                self.nodes[idx].flags |= FLAG_DELETED;
                self.active_count = self.active_count.saturating_sub(1);
                return true;
            }
        }
        false
    }

    /// Reconstruct the full filesystem path for `node_id` by walking its parent chain.
    pub fn reconstruct_path(&self, node_id: u32) -> PathBuf {
        let mut segments: Vec<&str> = Vec::with_capacity(12);
        let mut cur = node_id;
        let mut guard = 0usize;
        while cur != NO_PARENT && (cur as usize) < self.nodes.len() && guard < 128 {
            let node = &self.nodes[cur as usize];
            segments.push(self.node_name(node));
            cur = node.parent;
            guard += 1;
        }
        segments.reverse();
        let mut out = PathBuf::new();
        for (i, seg) in segments.into_iter().enumerate() {
            if i == 0 && seg.ends_with(':') {
                out.push(format!("{seg}\\"));
            } else {
                out.push(seg);
            }
        }
        out
    }

    /// Reconstruct the parent directory path string for display beneath the filename.
    pub fn reconstruct_parent_dir(&self, node_id: u32) -> String {
        let Some(node) = self.nodes.get(node_id as usize) else {
            return String::new();
        };
        if node.parent == NO_PARENT {
            return String::new();
        }
        self.reconstruct_path(node.parent)
            .to_string_lossy()
            .into_owned()
    }

    /// Return `true` if `node_id` is a strict descendant of `scope_dir_id`.
    #[inline]
    pub fn is_descendant_of(&self, node_id: u32, scope_dir_id: u32) -> bool {
        let Some(node) = self.nodes.get(node_id as usize) else {
            return false;
        };
        let mut cur = node.parent;
        let mut guard = 0usize;
        while cur != NO_PARENT && (cur as usize) < self.nodes.len() && guard < 128 {
            if cur == scope_dir_id {
                return true;
            }
            cur = self.nodes[cur as usize].parent;
            guard += 1;
        }
        false
    }

    /// Approximate heap memory consumed by the compact index (bytes).
    pub fn approx_memory_bytes(&self) -> usize {
        self.name_arena.capacity()
            + self.lower_arena.capacity()
            + self.nodes.capacity() * std::mem::size_of::<FileNode>()
            + self.dir_path_to_id.capacity() * (std::mem::size_of::<String>() + 36)
    }
}

/// Normalize a path into a case-insensitive key without trailing separators (except drive root).
pub fn normalize_path_key(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('/', "\\");
    let trimmed = raw.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{}\\", trimmed.to_ascii_lowercase())
    } else {
        trimmed.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_reconstructs_paths_and_checks_descendants() {
        let mut arena = ArenaIndex::new();
        let file_id = arena.upsert_path(
            Path::new("D:\\Documents\\Work\\Finance\\2026-预算.xlsx"),
            false,
            1024,
            1_700_000_000,
        );
        let other_id = arena.upsert_path(
            Path::new("D:\\Documents\\Personal\\notes.md"),
            false,
            256,
            1_700_000_000,
        );

        assert!(arena.nodes()[file_id as usize].has_non_ascii());
        assert!(!arena.nodes()[other_id as usize].has_non_ascii());
        assert_eq!(
            arena.node_name_lower_bytes(&arena.nodes()[other_id as usize]),
            b"notes.md"
        );

        let full = arena.reconstruct_path(file_id);
        assert_eq!(
            full.to_string_lossy().to_ascii_lowercase(),
            "d:\\documents\\work\\finance\\2026-预算.xlsx"
        );

        let finance_id = arena
            .find_dir_id(Path::new("D:\\Documents\\Work\\Finance"))
            .expect("finance dir indexed");
        assert!(arena.is_descendant_of(file_id, finance_id));
        assert!(!arena.is_descendant_of(other_id, finance_id));
    }

    #[test]
    fn arena_merge_from_preserves_parents_and_dir_lookup() {
        let mut a = ArenaIndex::new();
        a.upsert_path(Path::new("C:\\Alpha\\foo.txt"), false, 10, 100);

        let mut b = ArenaIndex::new();
        b.upsert_path(Path::new("G:\\Beta\\Item.csv"), false, 20, 200);

        a.merge_from(b);
        assert_eq!(a.len(), 6); // C:, Alpha, foo.txt, G:, Beta, Item.csv
        let beta_id = a.find_dir_id(Path::new("G:\\Beta")).expect("G:\\Beta merged");
        assert_eq!(
            a.reconstruct_path(beta_id).to_string_lossy().to_ascii_lowercase(),
            "g:\\beta"
        );
    }
}
