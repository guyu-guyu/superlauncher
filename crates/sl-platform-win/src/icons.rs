//! Native Windows application icon extractor & local PNG cache.
//!
//! Uses COM `IShellItemImageFactory::GetImage(64x64)` so both traditional `.lnk`/`.exe`
//! apps and UWP/MSIX `shell:AppsFolder` apps render crisp real icons, cached under
//! `%LocalAppData%\SuperLauncher\icon-cache\<hash>.png`.

use std::path::{Path, PathBuf};
use std::thread;

use flume::Sender;
use sl_protocol::AppEntry;

use crate::PlatformEvent;

/// Return `%LocalAppData%\SuperLauncher\icon-cache`.
pub fn icon_cache_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("SuperLauncher").join("icon-cache")
}

/// Deterministic cache file path for a given `app_id`.
pub fn cache_path_for_id(app_id: &str) -> PathBuf {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in app_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    icon_cache_dir().join(format!("{hash:016x}.png"))
}

/// Return the cached PNG path if it already exists on disk.
pub fn existing_cached_icon_path(app_id: &str) -> Option<PathBuf> {
    let path = cache_path_for_id(app_id);
    if path.is_file() { Some(path) } else { None }
}

/// Spawn a low-overhead background thread to extract missing app icons and stream
/// batches of `(app_id, icon_path)` updates back to the UI via `tx`.
pub fn spawn_icon_extraction(apps: Vec<AppEntry>, tx: Sender<PlatformEvent>) {
    let missing: Vec<AppEntry> = apps
        .into_iter()
        .filter(|a| a.icon_path.is_none())
        .collect();
    if missing.is_empty() {
        return;
    }

    let _ = thread::Builder::new()
        .name("sl-icon-extractor".into())
        .spawn(move || {
            #[cfg(target_os = "windows")]
            extract_icons_batch_windows(&missing, &tx);

            #[cfg(not(target_os = "windows"))]
            let _ = (&missing, &tx);
        });
}

#[cfg(target_os = "windows")]
fn extract_icons_batch_windows(apps: &[AppEntry], tx: &Sender<PlatformEvent>) {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    let cache_dir = icon_cache_dir();
    if let Err(err) = std::fs::create_dir_all(&cache_dir) {
        log::warn!("Failed to create icon cache dir '{}': {err}", cache_dir.display());
        return;
    }

    let com_initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };

    let mut batch: Vec<(String, PathBuf)> = Vec::with_capacity(16);
    for app in apps {
        let out_path = cache_path_for_id(&app.id);
        if out_path.is_file() {
            batch.push((app.id.clone(), out_path));
        } else if extract_single_icon(app, &out_path) {
            batch.push((app.id.clone(), out_path));
        }

        if batch.len() >= 16 {
            let chunk = std::mem::take(&mut batch);
            if tx.send(PlatformEvent::IconsUpdated(chunk)).is_err() {
                break;
            }
        }
    }

    if !batch.is_empty() {
        let _ = tx.send(PlatformEvent::IconsUpdated(batch));
    }

    if com_initialized {
        unsafe { CoUninitialize() };
    }
}

#[cfg(target_os = "windows")]
fn extract_single_icon(app: &AppEntry, out_path: &Path) -> bool {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::DeleteObject;
    use windows::Win32::UI::Shell::{
        FOLDERID_AppsFolder, IShellItem, IShellItemImageFactory, KF_FLAG_DEFAULT,
        SHCreateItemFromParsingName, SHCreateItemInKnownFolder, SIIGBF_BIGGERSIZEOK,
        SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
    };
    use windows_core::{HSTRING, Interface};

    use crate::apps::APPS_FOLDER_PREFIX;

    unsafe {
        let target_str = app.target_path.to_string_lossy();
        let shell_item: Option<IShellItem> = if let Some(aumid) = target_str.strip_prefix(APPS_FOLDER_PREFIX) {
            let h_aumid = HSTRING::from(aumid);
            SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, &h_aumid).ok()
        } else {
            let primary = app
                .shortcut_path
                .as_deref()
                .filter(|p| p.exists())
                .unwrap_or(&app.target_path);
            let h_path = HSTRING::from(primary.as_os_str());
            SHCreateItemFromParsingName(&h_path, None).ok().or_else(|| {
                let h_fallback = HSTRING::from(app.target_path.as_os_str());
                SHCreateItemFromParsingName(&h_fallback, None).ok()
            })
        };

        let Some(item) = shell_item else {
            return false;
        };
        let Ok(factory) = item.cast::<IShellItemImageFactory>() else {
            return false;
        };

        let size = SIZE { cx: 64, cy: 64 };
        let hbitmap = factory
            .GetImage(size, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)
            .or_else(|_| factory.GetImage(size, SIIGBF_RESIZETOFIT));

        let Ok(hbitmap) = hbitmap else {
            return false;
        };

        let saved = save_hbitmap_as_png(hbitmap, out_path);
        let _ = DeleteObject(hbitmap.into());
        saved
    }
}

#[cfg(target_os = "windows")]
unsafe fn save_hbitmap_as_png(
    hbitmap: windows::Win32::Graphics::Gdi::HBITMAP,
    out_path: &Path,
) -> bool {
    use std::ffi::c_void;
    use std::mem::size_of;

    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS,
        DeleteDC, GetDIBits, GetObjectW,
    };

    let mut bmp = BITMAP::default();
    if unsafe {
        GetObjectW(
            hbitmap.into(),
            size_of::<BITMAP>() as i32,
            Some(&mut bmp as *mut BITMAP as *mut c_void),
        )
    } == 0
    {
        return false;
    }

    let width = bmp.bmWidth;
    let height = bmp.bmHeight.abs();
    if width <= 0 || height <= 0 || width > 512 || height > 512 {
        return false;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        return false;
    }

    let scanlines = unsafe {
        GetDIBits(
            hdc,
            hbitmap,
            0,
            height as u32,
            Some(bgra.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    let _ = unsafe { DeleteDC(hdc) };

    if scanlines == 0 {
        return false;
    }

    // Check if all alpha bytes are zero (legacy 24-bit icons returned as 32-bit DIB).
    let any_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        dst[0] = src[2]; // R
        dst[1] = src[1]; // G
        dst[2] = src[0]; // B
        dst[3] = if any_alpha {
            src[3]
        } else if src[0] == 0 && src[1] == 0 && src[2] == 0 {
            0
        } else {
            255
        };
    }

    let Some(img) = image::RgbaImage::from_raw(width as u32, height as u32, rgba) else {
        return false;
    };

    img.save(out_path).is_ok()
}
