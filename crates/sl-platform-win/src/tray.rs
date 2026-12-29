//! System tray icon with show/hide, memory trim, and quit menu items.

use std::sync::Arc;

use anyhow::Result;
use flume::Sender;
use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::PlatformEvent;

/// Owns the live system tray icon; keep this alive for the lifetime of the app.
pub struct TrayController {
    _tray_icon: TrayIcon,
}

impl TrayController {
    /// Create the system tray icon and attach event handlers forwarding into `tx`.
    pub fn new(tx: Sender<PlatformEvent>) -> Result<Self> {
        let menu = Menu::new();
        let item_toggle = MenuItem::new("显示 / 隐藏主面板 (Alt+Space)", true, None);
        let item_settings = MenuItem::new("设置...", true, None);
        let item_trim = MenuItem::new("立即回收空闲内存", true, None);
        let item_quit = MenuItem::new("退出 SuperLauncher", true, None);

        let toggle_id: MenuId = item_toggle.id().clone();
        let settings_id: MenuId = item_settings.id().clone();
        let trim_id: MenuId = item_trim.id().clone();
        let quit_id: MenuId = item_quit.id().clone();

        menu.append(&item_toggle)?;
        menu.append(&item_settings)?;
        menu.append(&item_trim)?;
        menu.append(&PredefinedMenuItem::separator())?;
        menu.append(&item_quit)?;

        let icon = build_brand_icon()?;
        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("SuperLauncher (Alt+Space)")
            .with_icon(icon)
            .build()?;

        let tx_menu = tx.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            if event.id == toggle_id {
                let _ = tx_menu.send(PlatformEvent::ToggleMainPanel);
            } else if event.id == settings_id {
                let _ = tx_menu.send(PlatformEvent::OpenSettings);
            } else if event.id == trim_id {
                let _ = tx_menu.send(PlatformEvent::TrimMemoryNow);
            } else if event.id == quit_id {
                let _ = tx_menu.send(PlatformEvent::Quit);
            }
        })));

        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tx.send(PlatformEvent::ToggleMainPanel);
            }
        }));

        Ok(Self {
            _tray_icon: tray_icon,
        })
    }
}

/// Generate a crisp 32x32 4x4-supersampled RGBA SuperLauncher brand icon
/// (rounded blue-to-violet gradient badge with inner rim and white lightning bolt).
fn build_brand_icon() -> Result<Icon> {
    const SIZE: u32 = 32;
    const SS: u32 = 4; // 4x4 supersampling (16 samples per pixel)
    const SAMPLES: f32 = (SS * SS) as f32;

    // Lightning bolt polygon in [0..256] design coordinates (matches app_icon.svg/ico)
    const BOLT: [(f32, f32); 6] = [
        (144.0, 48.0),
        (72.0, 138.0),
        (126.0, 138.0),
        (112.0, 208.0),
        (184.0, 118.0),
        (130.0, 118.0),
    ];

    fn point_in_poly(px: f32, py: f32, poly: &[(f32, f32)]) -> bool {
        let mut inside = false;
        let mut j = poly.len() - 1;
        for i in 0..poly.len() {
            let (xi, yi) = poly[i];
            let (xj, yj) = poly[j];
            let intersects =
                ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi);
            if intersects {
                inside = !inside;
            }
            j = i;
        }
        inside
    }

    fn sd_rounded_box(px: f32, py: f32, half_size: f32, radius: f32) -> f32 {
        let qx = (px - 128.0).abs() - (half_size - radius);
        let qy = (py - 128.0).abs() - (half_size - radius);
        let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
        let inside = qx.max(qy).min(0.0);
        outside + inside - radius
    }

    let mut rgba = vec![0u8; (SIZE * SIZE * 4) as usize];

    for y in 0..SIZE {
        for x in 0..SIZE {
            let mut acc_r = 0.0_f32;
            let mut acc_g = 0.0_f32;
            let mut acc_b = 0.0_f32;
            let mut acc_a = 0.0_f32;

            for sy in 0..SS {
                for sx in 0..SS {
                    let u = (x as f32 + (sx as f32 + 0.5) / SS as f32) / SIZE as f32 * 256.0;
                    let v = (y as f32 + (sy as f32 + 0.5) / SS as f32) / SIZE as f32 * 256.0;

                    let sd = sd_rounded_box(u, v, 118.0, 54.0);
                    if sd > 0.0 {
                        continue;
                    }

                    // Diagonal 3-stop gradient: #4F8CFF -> #6366F1 -> #7C3AED
                    let t = (((u - 20.0) + (v - 16.0)) / 440.0).clamp(0.0, 1.0);
                    let (mut r, mut g, mut b) = if t < 0.52 {
                        let k = t / 0.52;
                        (
                            79.0 + (99.0 - 79.0) * k,
                            140.0 + (102.0 - 140.0) * k,
                            255.0 + (241.0 - 255.0) * k,
                        )
                    } else {
                        let k = (t - 0.52) / 0.48;
                        (
                            99.0 + (124.0 - 99.0) * k,
                            102.0 + (58.0 - 102.0) * k,
                            241.0 + (237.0 - 241.0) * k,
                        )
                    };

                    // Subtle inner highlight rim along top-left
                    if sd > -7.0 {
                        let rim_alpha = (0.34 * (1.0 - t * 0.72)).clamp(0.06, 0.34);
                        r = r * (1.0 - rim_alpha) + 255.0 * rim_alpha;
                        g = g * (1.0 - rim_alpha) + 255.0 * rim_alpha;
                        b = b * (1.0 - rim_alpha) + 255.0 * rim_alpha;
                    }

                    // Crisp white lightning bolt
                    if point_in_poly(u, v, &BOLT) {
                        let bt = ((v - 48.0) / 160.0).clamp(0.0, 1.0);
                        r = 255.0 - 20.0 * bt;
                        g = 255.0 - 13.0 * bt;
                        b = 255.0;
                    }

                    acc_r += r;
                    acc_g += g;
                    acc_b += b;
                    acc_a += 1.0;
                }
            }

            let idx = ((y * SIZE + x) * 4) as usize;
            if acc_a > 0.0 {
                rgba[idx] = (acc_r / acc_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (acc_g / acc_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (acc_b / acc_a).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = ((acc_a / SAMPLES) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    Ok(Icon::from_rgba(rgba, SIZE, SIZE)?)
}
