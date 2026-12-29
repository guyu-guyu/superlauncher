//! Application discovery combining Start Menu `.lnk` shortcuts and Windows
//! `shell:AppsFolder` (covers UWP / MSIX apps such as 终端, 计算器, 画图, 商店).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use sl_protocol::AppEntry;

use crate::icons::existing_cached_icon_path;

/// Prefix stored in `AppEntry.target_path` for `shell:AppsFolder` UWP/MSIX apps.
pub const APPS_FOLDER_PREFIX: &str = "shell:AppsFolder\\";

/// Scan both Start Menu Programs (`.lnk`) and `shell:AppsFolder` (UWP/MSIX apps),
/// deduplicating by display name and pre-attaching any already-cached icon paths.
pub fn scan_start_menu_apps() -> Vec<AppEntry> {
    let mut roots = Vec::new();
    if let Ok(program_data) = std::env::var("ProgramData") {
        roots.push(
            PathBuf::from(program_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }
    if let Ok(app_data) = std::env::var("APPDATA") {
        roots.push(
            PathBuf::from(app_data)
                .join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs"),
        );
    }

    let mut apps = scan_shortcut_roots(&roots);

    #[cfg(target_os = "windows")]
    {
        let mut seen_names: HashSet<String> = apps.iter().map(|a| a.name.to_lowercase()).collect();
        for uwp_app in scan_apps_folder_windows() {
            if seen_names.insert(uwp_app.name.to_lowercase()) {
                apps.push(uwp_app);
            }
        }
    }

    for app in &mut apps {
        if app.icon_path.is_none() {
            app.icon_path = existing_cached_icon_path(&app.id);
        }
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

/// Scan the given directories recursively for `.lnk` shortcuts.
pub fn scan_shortcut_roots(roots: &[PathBuf]) -> Vec<AppEntry> {
    let mut lnk_files = Vec::new();
    for root in roots {
        if root.exists() {
            collect_lnk_files(root, &mut lnk_files);
        }
    }

    #[cfg(target_os = "windows")]
    {
        resolve_links_windows(&lnk_files)
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = lnk_files;
        Vec::new()
    }
}

fn collect_lnk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_lnk_files(&path, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
        {
            out.push(path);
        }
    }
}

fn should_skip_shortcut(name: &str, target_path: &Path) -> bool {
    let lower_name = name.to_lowercase();
    let skip_terms = [
        "uninstall",
        "卸载",
        "readme",
        "help",
        "帮助",
        "manual",
        "documentation",
        "license",
        "website",
        "release notes",
    ];
    if skip_terms.iter().any(|t| lower_name.contains(t)) {
        return true;
    }

    let lower_target = target_path.to_string_lossy().to_lowercase();
    if lower_target.contains("unins000.exe")
        || lower_target.contains("uninstall")
        || lower_target.ends_with(".chm")
        || lower_target.ends_with(".url")
        || lower_target.ends_with(".html")
        || lower_target.ends_with(".txt")
    {
        return true;
    }

    false
}

#[cfg(target_os = "windows")]
fn resolve_links_windows(lnk_files: &[PathBuf]) -> Vec<AppEntry> {
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile, STGM_READ,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows_core::{HSTRING, Interface};

    let mut apps = Vec::new();
    let mut seen_ids = HashSet::new();

    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    for lnk_path in lnk_files {
        let Some(stem) = lnk_path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let display_name = stem.trim().to_string();
        if display_name.is_empty() {
            continue;
        }

        let resolved = unsafe {
            let link: IShellLinkW =
                match CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) {
                    Ok(link) => link,
                    Err(_) => continue,
                };
            let persist: IPersistFile = match link.cast() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let h_lnk = HSTRING::from(lnk_path.as_os_str());
            if persist.Load(&h_lnk, STGM_READ).is_err() {
                continue;
            }

            let mut target_buf = [0u16; 1024];
            let mut find_data = WIN32_FIND_DATAW::default();
            let _ = link.GetPath(&mut target_buf, &mut find_data, 0);
            let target_str = utf16_slice_to_string(&target_buf);

            let mut args_buf = [0u16; 1024];
            let _ = link.GetArguments(&mut args_buf);
            let args_str = utf16_slice_to_string(&args_buf);

            let mut wd_buf = [0u16; 1024];
            let _ = link.GetWorkingDirectory(&mut wd_buf);
            let wd_str = utf16_slice_to_string(&wd_buf);

            (target_str, args_str, wd_str)
        };

        let target_path = if resolved.0.is_empty() {
            lnk_path.clone()
        } else {
            PathBuf::from(&resolved.0)
        };

        if should_skip_shortcut(&display_name, &target_path) {
            continue;
        }

        let dedup_key = format!(
            "{}|{}",
            display_name.to_lowercase(),
            target_path.to_string_lossy().to_lowercase()
        );
        if !seen_ids.insert(dedup_key.clone()) {
            continue;
        }

        let mut keywords = Vec::new();
        if let Some(exe_stem) = target_path.file_stem().and_then(|s| s.to_str()) {
            if !exe_stem.eq_ignore_ascii_case(&display_name) {
                keywords.push(exe_stem.to_string());
            }
        }

        apps.push(AppEntry {
            id: dedup_key,
            name: display_name,
            target_path,
            arguments: if resolved.1.is_empty() {
                None
            } else {
                Some(resolved.1)
            },
            working_dir: if resolved.2.is_empty() {
                None
            } else {
                Some(PathBuf::from(resolved.2))
            },
            shortcut_path: Some(lnk_path.clone()),
            icon_path: None,
            pinyin_full: String::new(),
            pinyin_initials: String::new(),
            keywords,
        });
    }

    if com_initialized {
        unsafe { CoUninitialize() };
    }

    apps
}

/// Enumerate all installed apps from `shell:AppsFolder` (includes Windows 11 UWP/MSIX apps
/// like "终端" / Windows Terminal, "计算器", "画图", "Microsoft Store", etc.).
#[cfg(target_os = "windows")]
fn scan_apps_folder_windows() -> Vec<AppEntry> {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
        SHGetKnownFolderItem, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
    };

    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    unsafe {
        let folder: IShellItem = match SHGetKnownFolderItem(
            &FOLDERID_AppsFolder,
            KF_FLAG_DEFAULT,
            None,
        ) {
            Ok(item) => item,
            Err(err) => {
                log::warn!("SHGetKnownFolderItem(FOLDERID_AppsFolder) failed: {err}");
                if com_initialized {
                    CoUninitialize();
                }
                return apps;
            }
        };

        let enumerator: IEnumShellItems = match folder.BindToHandler(None, &BHID_EnumItems) {
            Ok(e) => e,
            Err(err) => {
                log::warn!("AppsFolder BindToHandler(BHID_EnumItems) failed: {err}");
                if com_initialized {
                    CoUninitialize();
                }
                return apps;
            }
        };

        let mut items: [Option<IShellItem>; 1] = [None];
        let mut fetched = 0u32;
        while enumerator.Next(&mut items, Some(&mut fetched)).is_ok() && fetched > 0 {
            if let Some(shell_item) = items[0].take() {
                let display_name = shell_item
                    .GetDisplayName(SIGDN_NORMALDISPLAY)
                    .ok()
                    .and_then(|pw| {
                        let s = pw.to_string().ok();
                        CoTaskMemFree(Some(pw.0 as *const _));
                        s
                    })
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();

                let parsing_name = shell_item
                    .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                    .ok()
                    .and_then(|pw| {
                        let s = pw.to_string().ok();
                        CoTaskMemFree(Some(pw.0 as *const _));
                        s
                    })
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default();

                if display_name.is_empty() || parsing_name.is_empty() {
                    continue;
                }

                let target_str = format!("{APPS_FOLDER_PREFIX}{parsing_name}");
                let target_path = PathBuf::from(&target_str);
                if should_skip_shortcut(&display_name, &target_path) {
                    continue;
                }

                let id = format!(
                    "appsfolder|{}|{}",
                    display_name.to_lowercase(),
                    parsing_name.to_lowercase()
                );
                if !seen.insert(id.clone()) {
                    continue;
                }

                // Add helpful English/AUMID keywords (e.g. "WindowsTerminal" -> "terminal")
                let mut keywords = Vec::new();
                if let Some(pkg) = parsing_name.split('_').next() {
                    for seg in pkg.split('.') {
                        if seg.len() >= 3 && !seg.eq_ignore_ascii_case("microsoft") {
                            keywords.push(seg.to_string());
                        }
                    }
                }

                apps.push(AppEntry {
                    id,
                    name: display_name,
                    target_path,
                    arguments: None,
                    working_dir: None,
                    shortcut_path: None,
                    icon_path: None,
                    pinyin_full: String::new(),
                    pinyin_initials: String::new(),
                    keywords,
                });
            }
            fetched = 0;
        }
    }

    if com_initialized {
        unsafe { CoUninitialize() };
    }

    apps
}

#[cfg(target_os = "windows")]
fn utf16_slice_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn scans_start_menu_and_apps_folder_including_uwp_apps() {
        let apps = scan_start_menu_apps();
        assert!(!apps.is_empty(), "should discover installed Windows apps");
        let uwp_count = apps
            .iter()
            .filter(|a| a.target_path.to_string_lossy().starts_with(APPS_FOLDER_PREFIX))
            .count();
        assert!(uwp_count > 0, "should discover UWP/MSIX apps from shell:AppsFolder");
        let terminal = apps
            .iter()
            .find(|a| a.name.contains("终端") || a.name.to_lowercase().contains("terminal"));
        println!(
            "Discovered {} total apps ({} from AppsFolder); terminal match: {:?}",
            apps.len(),
            uwp_count,
            terminal.map(|t| (&t.name, &t.target_path))
        );
    }
}
