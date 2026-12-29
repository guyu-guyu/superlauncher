//! Directory & cloud-file filter policy (Lumen / Arke style).
//!
//! Automatically skips noisy build/system directories (`node_modules`, `.git`, `target`,
//! `WinSxS`, `$Recycle.Bin`, etc.) and guards against OneDrive / cloud-placeholder
//! hydration on Windows by inspecting file attributes without opening file contents.

use std::collections::HashSet;
use std::path::Path;

/// Windows file attribute flags indicating cloud-only / offline placeholders.
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x0000_1000;
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Policy controlling which directories and files are excluded from indexing or previewing.
#[derive(Debug, Clone)]
pub struct FilterPolicy {
    ignored_dir_names: HashSet<String>,
    ignored_extensions: HashSet<String>,
    skip_hidden_dirs: bool,
    skip_cloud_placeholders: bool,
}

impl Default for FilterPolicy {
    fn default() -> Self {
        Self::default_lumen()
    }
}

impl FilterPolicy {
    /// Lumen/Arke default filter policy tuned for fast, low-memory developer machines.
    pub fn default_lumen() -> Self {
        let ignored_dirs = [
            "node_modules",
            ".git",
            ".hg",
            ".svn",
            "target",
            "winsxs",
            "$recycle.bin",
            "system volume information",
            "$windows.~bt",
            "$windows.~ws",
            "recovery",
            "__pycache__",
            ".venv",
            "venv",
            ".next",
            ".nuxt",
            ".turbo",
            ".parcel-cache",
            ".cache",
            ".cargo",
            ".rustup",
            "obj",
            "packages",
            "temp",
            "tmp",
            "crashdumps",
            "msocache",
            "perflogs",
            "servicing",
            "installer",
            "installer2",
            "package cache",
            "nvidia corporation",
            "softwaredistribution",
            "catroot2",
            "driverstore",
            "prefetch",
            "assembly",
        ];

        let ignored_exts = ["tmp", "bak", "swp", "lock", "etl", "dmp", "cab"];

        Self {
            ignored_dir_names: ignored_dirs.into_iter().map(String::from).collect(),
            ignored_extensions: ignored_exts.into_iter().map(String::from).collect(),
            skip_hidden_dirs: false,
            skip_cloud_placeholders: true,
        }
    }

    /// Add an additional ignored directory name (case-insensitive).
    pub fn ignore_dir(&mut self, name: impl Into<String>) {
        self.ignored_dir_names
            .insert(name.into().to_ascii_lowercase());
    }

    /// Return `true` if a directory with the given basename should be pruned during scan.
    pub fn should_skip_dir_name(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        if self.ignored_dir_names.contains(&lower) {
            return true;
        }
        if self.skip_hidden_dirs && lower.starts_with('.') {
            return true;
        }
        false
    }

    /// Return `true` if any path component matches an ignored directory name.
    pub fn should_skip_path(&self, path: &Path) -> bool {
        for comp in path.components() {
            if let Some(seg) = comp.as_os_str().to_str() {
                if self.should_skip_dir_name(seg) {
                    return true;
                }
            }
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            if self.ignored_extensions.contains(&ext.to_ascii_lowercase()) {
                return true;
            }
        }
        false
    }

    /// Return `true` if the Windows file attribute bitmask represents an offline / cloud
    /// placeholder (e.g. OneDrive Files On-Demand) whose content should NOT be hydrated.
    pub fn is_cloud_placeholder_attrs(attrs: u32) -> bool {
        const MASK: u32 = FILE_ATTRIBUTE_OFFLINE
            | FILE_ATTRIBUTE_RECALL_ON_OPEN
            | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
        (attrs & MASK) != 0
    }

    /// Check whether `path` is a cloud placeholder on Windows using metadata attributes only
    /// (never opens file contents, so OneDrive will never download the file).
    pub fn is_cloud_placeholder(&self, path: &Path) -> bool {
        if !self.skip_cloud_placeholders {
            return false;
        }
        is_cloud_placeholder_path(path)
    }
}

/// Platform check for Windows cloud placeholder attributes (`GetFileAttributesW` / `MetadataExt`).
pub fn is_cloud_placeholder_path(path: &Path) -> bool {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::MetadataExt;
        match std::fs::symlink_metadata(path) {
            Ok(meta) => FilterPolicy::is_cloud_placeholder_attrs(meta.file_attributes()),
            Err(_) => false,
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_noisy_directories_case_insensitively() {
        let policy = FilterPolicy::default_lumen();
        assert!(policy.should_skip_dir_name("node_modules"));
        assert!(policy.should_skip_dir_name("NODE_MODULES"));
        assert!(policy.should_skip_dir_name(".git"));
        assert!(policy.should_skip_dir_name("target"));
        assert!(policy.should_skip_dir_name("WinSxS"));
        assert!(policy.should_skip_dir_name("$Recycle.Bin"));
        assert!(!policy.should_skip_dir_name("Finance"));
        assert!(!policy.should_skip_dir_name("Documents"));
    }

    #[test]
    fn skips_nested_ignored_paths() {
        let policy = FilterPolicy::default_lumen();
        assert!(policy.should_skip_path(Path::new("F:\\Projects\\app\\node_modules\\pkg\\index.js")));
        assert!(policy.should_skip_path(Path::new("F:\\Projects\\app\\.git\\objects\\ab")));
        assert!(!policy.should_skip_path(Path::new("F:\\Projects\\app\\src\\main.rs")));
    }

    #[test]
    fn detects_cloud_placeholder_attributes() {
        assert!(FilterPolicy::is_cloud_placeholder_attrs(
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        ));
        assert!(FilterPolicy::is_cloud_placeholder_attrs(
            FILE_ATTRIBUTE_OFFLINE
        ));
        assert!(FilterPolicy::is_cloud_placeholder_attrs(
            FILE_ATTRIBUTE_RECALL_ON_OPEN | 0x20
        ));
        assert!(!FilterPolicy::is_cloud_placeholder_attrs(0x20)); // FILE_ATTRIBUTE_ARCHIVE
    }
}
