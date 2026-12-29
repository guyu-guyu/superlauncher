//! Pure Rust vector annotation model, high-quality software rasterizer
//! (Rect, Ellipse, Arrow, Pen, Highlighter, Mosaic, auto-incrementing StepBadge, Text + Undo/Redo),
//! color/size style presets, and floating toolbar / loupe anti-overflow layout calculation.

use crate::capture::ScreenRect;

/// Active annotation tool in the screenshot overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnnotationTool {
    #[default]
    None,
    Rect,
    Ellipse,
    Arrow,
    Pen,
    Highlighter,
    Mosaic,
    StepBadge,
    Text,
}

impl AnnotationTool {
    /// Returns `true` when a drawing/annotation tool is active (shows the secondary style bar).
    #[inline]
    pub const fn is_drawing_tool(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Default annotation stroke/badge color (`#EF4444` Coral Red).
pub const DEFAULT_ANNOTATION_COLOR: u32 = 0xEF4444;

/// Default alpha opacity for the translucent `Highlighter` tool (~43% so underlying text stays legible).
pub const DEFAULT_HIGHLIGHTER_ALPHA: u8 = 110;

/// 8-color Snow-Shot palette for the secondary property bar:
/// Red, Orange, Yellow, Green, Blue, Purple, White, Near-Black.
pub const PALETTE_COLORS: [u32; 8] = [
    0xEF4444, // Red
    0xF59E0B, // Orange
    0xEAB308, // Yellow
    0x22C55E, // Green
    0x4F8CFF, // Blue
    0xA855F7, // Purple
    0xFFFFFF, // White
    0x111827, // Black
];

/// Three-tier stroke / size preset shared across drawing tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StrokeSize {
    Small,
    #[default]
    Medium,
    Large,
}

impl StrokeSize {
    pub const ALL: [StrokeSize; 3] = [StrokeSize::Small, StrokeSize::Medium, StrokeSize::Large];

    /// Line / outline thickness in pixels (`2px` / `4px` / `7px`).
    #[inline]
    pub const fn stroke_thickness(self) -> u32 {
        match self {
            Self::Small => 2,
            Self::Medium => 4,
            Self::Large => 7,
        }
    }

    /// Translucent highlighter brush width in pixels.
    #[inline]
    pub const fn highlighter_thickness(self) -> u32 {
        match self {
            Self::Small => 12,
            Self::Medium => 20,
            Self::Large => 30,
        }
    }

    /// Mosaic pixelation block size (`8px` / `14px` / `22px`).
    #[inline]
    pub const fn mosaic_block_size(self) -> i32 {
        match self {
            Self::Small => 8,
            Self::Medium => 14,
            Self::Large => 22,
        }
    }

    /// Mosaic brush radius in pixels.
    #[inline]
    pub const fn mosaic_brush_radius(self) -> i32 {
        match self {
            Self::Small => 12,
            Self::Medium => 18,
            Self::Large => 28,
        }
    }

    /// Text annotation font pixel height (`16px` / `24px` / `34px`).
    #[inline]
    pub const fn font_size(self) -> u32 {
        match self {
            Self::Small => 16,
            Self::Medium => 24,
            Self::Large => 34,
        }
    }

    /// StepBadge circle radius in pixels.
    #[inline]
    pub const fn badge_radius(self) -> i32 {
        match self {
            Self::Small => 10,
            Self::Medium => 13,
            Self::Large => 16,
        }
    }
}

/// Persistent annotation style remembered across screenshot sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnnotationStyle {
    pub color: u32,
    pub size: StrokeSize,
}

impl Default for AnnotationStyle {
    fn default() -> Self {
        Self {
            color: DEFAULT_ANNOTATION_COLOR,
            size: StrokeSize::Medium,
        }
    }
}

impl AnnotationStyle {
    pub fn set_color(&mut self, color: u32) {
        self.color = color;
    }

    pub fn set_size(&mut self, size: StrokeSize) {
        self.size = size;
    }
}

/// A single vector/pixel annotation stored in virtual-frame local coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Annotation {
    Rect {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: u32,
        thickness: u32,
    },
    Ellipse {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: u32,
        thickness: u32,
    },
    Arrow {
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        color: u32,
        thickness: u32,
    },
    Pen {
        points: Vec<(i32, i32)>,
        color: u32,
        thickness: u32,
    },
    Highlighter {
        points: Vec<(i32, i32)>,
        color: u32,
        thickness: u32,
        alpha: u8,
    },
    Mosaic {
        points: Vec<(i32, i32)>,
        brush_radius: i32,
        block_size: i32,
    },
    StepBadge {
        x: i32,
        y: i32,
        number: u32,
        radius: i32,
        bg_color: u32,
    },
    Text {
        x: i32,
        y: i32,
        text: String,
        color: u32,
        font_size: u32,
    },
}

/// Undo/Redo stack of annotations for the current screenshot session.
#[derive(Debug, Default, Clone)]
pub struct AnnotationStack {
    items: Vec<Annotation>,
    redo_stack: Vec<Annotation>,
}

impl AnnotationStack {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    /// Push a newly committed annotation and clear the redo history.
    pub fn push(&mut self, ann: Annotation) {
        self.items.push(ann);
        self.redo_stack.clear();
    }

    /// Undo the latest annotation, moving it onto `redo_stack`.
    pub fn undo(&mut self) -> Option<Annotation> {
        let popped = self.items.pop()?;
        self.redo_stack.push(popped.clone());
        Some(popped)
    }

    /// Redo the most recently undone annotation, restoring it onto `items`.
    pub fn redo(&mut self) -> Option<Annotation> {
        let restored = self.redo_stack.pop()?;
        self.items.push(restored.clone());
        Some(restored)
    }

    pub fn can_undo(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.redo_stack.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[Annotation] {
        &self.items
    }

    /// Return the next auto-incrementing step badge number (1, 2, 3...).
    pub fn next_step_number(&self) -> u32 {
        let count = self
            .items
            .iter()
            .filter(|a| matches!(a, Annotation::StepBadge { .. }))
            .count();
        (count as u32) + 1
    }
}

/// Computed screen placement of the floating annotation toolbar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarLayout {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    /// `true` when bottom space was insufficient and the toolbar flipped above the selection.
    pub placed_above: bool,
}

impl ToolbarLayout {
    #[inline]
    pub const fn rect(self) -> ScreenRect {
        ScreenRect::new(self.x, self.y, self.width, self.height)
    }
}

/// Combined placement for the primary floating toolbar and optional secondary property bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DualToolbarLayout {
    pub primary: ToolbarLayout,
    pub secondary: Option<ScreenRect>,
    /// `true` when the secondary property bar sits above the primary toolbar.
    pub secondary_above_primary: bool,
}

/// Compute anti-overflow floating toolbar position relative to `selection` inside `(screen_w, screen_h)`.
///
/// - Prefers placing the toolbar directly below the selection (`selection.bottom() + gap`),
///   right-aligned to `selection.right()` (or left-aligned if wider).
/// - If bottom space is insufficient, flips above the selection (`selection.y - gap - toolbar_h`).
/// - Always clamps horizontally and vertically within `[margin, screen - margin]`.
pub fn compute_toolbar_layout(
    selection: ScreenRect,
    screen_w: i32,
    screen_h: i32,
    toolbar_w: i32,
    toolbar_h: i32,
) -> ToolbarLayout {
    const GAP: i32 = 10;
    const MARGIN: i32 = 8;

    let below_y = selection.bottom() + GAP;
    let fits_below = below_y + toolbar_h + MARGIN <= screen_h;
    let (y, placed_above) = if fits_below {
        (below_y, false)
    } else {
        let above_y = selection.y - GAP - toolbar_h;
        if above_y >= MARGIN {
            (above_y, true)
        } else {
            // Selection spans nearly full screen height: anchor inside near bottom.
            ((screen_h - toolbar_h - MARGIN).max(MARGIN), false)
        }
    };

    // Align right edge with selection right edge when possible, then clamp within screen.
    let preferred_x = selection.right() - toolbar_w;
    let max_x = (screen_w - toolbar_w - MARGIN).max(MARGIN);
    let x = preferred_x.clamp(MARGIN, max_x);

    ToolbarLayout {
        x,
        y,
        width: toolbar_w,
        height: toolbar_h,
        placed_above,
    }
}

/// Compute anti-overflow placement for both the primary toolbar (`48px`) and optional secondary
/// property bar (`38px`) so neither overlaps the other or overflows the screen bounds.
pub fn compute_dual_toolbar_layout(
    selection: ScreenRect,
    screen_w: i32,
    screen_h: i32,
    primary_w: i32,
    primary_h: i32,
    secondary_dims: Option<(i32, i32)>,
) -> DualToolbarLayout {
    const GAP: i32 = 10;
    const SUB_GAP: i32 = 6;
    const MARGIN: i32 = 8;

    let Some((sec_w, sec_h)) = secondary_dims else {
        let primary = compute_toolbar_layout(selection, screen_w, screen_h, primary_w, primary_h);
        return DualToolbarLayout {
            primary,
            secondary: None,
            secondary_above_primary: false,
        };
    };

    let total_h = primary_h + SUB_GAP + sec_h;
    let below_primary_y = selection.bottom() + GAP;
    let fits_both_below = below_primary_y + total_h + MARGIN <= screen_h;

    let above_primary_y = selection.y - GAP - primary_h;
    let above_sec_y = above_primary_y - SUB_GAP - sec_h;
    let fits_both_above = above_sec_y >= MARGIN;

    let (primary_y, sec_y, placed_above, secondary_above_primary) = if fits_both_below {
        (
            below_primary_y,
            below_primary_y + primary_h + SUB_GAP,
            false,
            false,
        )
    } else if fits_both_above {
        (above_primary_y, above_sec_y, true, true)
    } else {
        // Near-fullscreen selection: stack both cleanly inside the bottom of the screen.
        let clamped_sec_y = (screen_h - sec_h - MARGIN).max(MARGIN + primary_h + SUB_GAP);
        let clamped_primary_y = (clamped_sec_y - SUB_GAP - primary_h).max(MARGIN);
        (clamped_primary_y, clamped_sec_y, false, false)
    };

    let max_px = (screen_w - primary_w - MARGIN).max(MARGIN);
    let primary_x = (selection.right() - primary_w).clamp(MARGIN, max_px);

    let max_sx = (screen_w - sec_w - MARGIN).max(MARGIN);
    let sec_x = primary_x.clamp(MARGIN, max_sx);

    DualToolbarLayout {
        primary: ToolbarLayout {
            x: primary_x,
            y: primary_y,
            width: primary_w,
            height: primary_h,
            placed_above,
        },
        secondary: Some(ScreenRect::new(sec_x, sec_y, sec_w, sec_h)),
        secondary_above_primary,
    }
}

/// Compute anti-overflow position for the pixel magnifier loupe near `(cursor_x, cursor_y)`.
pub fn compute_loupe_rect(
    cursor_x: i32,
    cursor_y: i32,
    screen_w: i32,
    screen_h: i32,
    loupe_w: i32,
    loupe_h: i32,
) -> ScreenRect {
    const OFFSET: i32 = 20;
    const MARGIN: i32 = 8;

    let pref_x = cursor_x + OFFSET;
    let x = if pref_x + loupe_w + MARGIN <= screen_w {
        pref_x
    } else {
        (cursor_x - OFFSET - loupe_w).clamp(MARGIN, (screen_w - loupe_w - MARGIN).max(MARGIN))
    };

    let pref_y = cursor_y + OFFSET;
    let y = if pref_y + loupe_h + MARGIN <= screen_h {
        pref_y
    } else {
        (cursor_y - OFFSET - loupe_h).clamp(MARGIN, (screen_h - loupe_h - MARGIN).max(MARGIN))
    };

    ScreenRect::new(x, y, loupe_w, loupe_h)
}

/// Pixel channel order for software compositing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelOrder {
    Rgba,
    Bgra,
}

/// Composite all annotations onto an RGBA8 canvas (`offset_x`, `offset_y` is the canvas origin in
/// annotation coordinate space, e.g. `selection.x, selection.y`).
pub fn composite_annotations_rgba(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    annotations: &[Annotation],
    offset_x: i32,
    offset_y: i32,
) {
    composite_annotations(
        rgba,
        width,
        height,
        PixelOrder::Rgba,
        annotations,
        offset_x,
        offset_y,
        None,
    );
}

/// Composite all annotations onto a BGRA8 canvas (used for zero-flicker live Win32 overlay preview),
/// optionally clipped to `clip_rect` in canvas coordinates.
#[allow(clippy::too_many_arguments)]
pub fn composite_annotations_bgra(
    bgra: &mut [u8],
    width: u32,
    height: u32,
    annotations: &[Annotation],
    offset_x: i32,
    offset_y: i32,
    clip_rect: Option<ScreenRect>,
) {
    composite_annotations(
        bgra,
        width,
        height,
        PixelOrder::Bgra,
        annotations,
        offset_x,
        offset_y,
        clip_rect,
    );
}

#[allow(clippy::too_many_arguments)]
fn composite_annotations(
    buf: &mut [u8],
    width: u32,
    height: u32,
    order: PixelOrder,
    annotations: &[Annotation],
    offset_x: i32,
    offset_y: i32,
    clip: Option<ScreenRect>,
) {
    let w = width as i32;
    let h = height as i32;
    if w <= 0 || h <= 0 || buf.len() < (w as usize) * (h as usize) * 4 {
        return;
    }
    let clip_rect = clip
        .unwrap_or_else(|| ScreenRect::new(0, 0, w, h))
        .clamp_to_bounds(w, h);
    if clip_rect.is_empty() {
        return;
    }

    let mut canvas = Canvas {
        buf,
        w,
        order,
        clip: clip_rect,
    };

    for ann in annotations {
        match ann {
            Annotation::Rect {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
            } => {
                let r = ScreenRect::from_points(
                    x0 - offset_x,
                    y0 - offset_y,
                    x1 - offset_x,
                    y1 - offset_y,
                );
                canvas.draw_rect_outline(r, *color, (*thickness).max(1) as i32);
            }
            Annotation::Ellipse {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
            } => {
                let r = ScreenRect::from_points(
                    x0 - offset_x,
                    y0 - offset_y,
                    x1 - offset_x,
                    y1 - offset_y,
                );
                canvas.draw_ellipse_outline(r, *color, (*thickness).max(1) as f32);
            }
            Annotation::Arrow {
                x0,
                y0,
                x1,
                y1,
                color,
                thickness,
            } => {
                canvas.draw_arrow(
                    x0 - offset_x,
                    y0 - offset_y,
                    x1 - offset_x,
                    y1 - offset_y,
                    *color,
                    (*thickness).max(1) as i32,
                );
            }
            Annotation::Pen {
                points,
                color,
                thickness,
            } => {
                let radius = (((*thickness).max(1) as i32) + 1) / 2;
                if points.len() == 1 {
                    let (px, py) = points[0];
                    canvas.fill_circle(px - offset_x, py - offset_y, radius, *color);
                } else {
                    for pair in points.windows(2) {
                        let (ax, ay) = pair[0];
                        let (bx, by) = pair[1];
                        canvas.draw_thick_line(
                            ax - offset_x,
                            ay - offset_y,
                            bx - offset_x,
                            by - offset_y,
                            radius,
                            *color,
                        );
                    }
                }
            }
            Annotation::Highlighter {
                points,
                color,
                thickness,
                alpha,
            } => {
                canvas.draw_highlighter(
                    points,
                    offset_x,
                    offset_y,
                    *color,
                    (*thickness).max(4) as f32,
                    *alpha,
                );
            }
            Annotation::Mosaic {
                points,
                brush_radius,
                block_size,
            } => {
                let blk = (*block_size).max(4);
                let rad = (*brush_radius).max(blk);
                for &(px, py) in points {
                    canvas.apply_mosaic_brush(px - offset_x, py - offset_y, rad, blk);
                }
            }
            Annotation::StepBadge {
                x,
                y,
                number,
                radius,
                bg_color,
            } => {
                let cx = x - offset_x;
                let cy = y - offset_y;
                let r = (*radius).max(10);
                // Crisp subtle white outer ring + filled badge + white digit
                canvas.fill_circle(cx, cy, r + 1, 0xFFFFFF);
                canvas.fill_circle(cx, cy, r, *bg_color);
                canvas.draw_badge_number(cx, cy, *number, 0xFFFFFF);
            }
            Annotation::Text {
                x,
                y,
                text,
                color,
                font_size,
            } => {
                if !text.is_empty() {
                    canvas.draw_text(
                        x - offset_x,
                        y - offset_y,
                        text,
                        *color,
                        (*font_size).clamp(10, 96),
                    );
                }
            }
        }
    }
}

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: i32,
    order: PixelOrder,
    clip: ScreenRect,
}

impl Canvas<'_> {
    #[inline]
    fn set_pixel(&mut self, x: i32, y: i32, rgb: u32) {
        if !self.clip.contains(x, y) {
            return;
        }
        let idx = ((y as usize) * (self.w as usize) + (x as usize)) * 4;
        let r = ((rgb >> 16) & 0xFF) as u8;
        let g = ((rgb >> 8) & 0xFF) as u8;
        let b = (rgb & 0xFF) as u8;
        match self.order {
            PixelOrder::Rgba => {
                self.buf[idx] = r;
                self.buf[idx + 1] = g;
                self.buf[idx + 2] = b;
                self.buf[idx + 3] = 255;
            }
            PixelOrder::Bgra => {
                self.buf[idx] = b;
                self.buf[idx + 1] = g;
                self.buf[idx + 2] = r;
                self.buf[idx + 3] = 255;
            }
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: i32, y: i32, rgb: u32, alpha: f32) {
        if alpha <= 0.0 || !self.clip.contains(x, y) {
            return;
        }
        let a = alpha.clamp(0.0, 1.0);
        if a >= 0.999 {
            self.set_pixel(x, y, rgb);
            return;
        }
        let idx = ((y as usize) * (self.w as usize) + (x as usize)) * 4;
        let sr = ((rgb >> 16) & 0xFF) as f32;
        let sg = ((rgb >> 8) & 0xFF) as f32;
        let sb = (rgb & 0xFF) as f32;
        let inv = 1.0 - a;
        match self.order {
            PixelOrder::Rgba => {
                self.buf[idx] = (self.buf[idx] as f32 * inv + sr * a).round() as u8;
                self.buf[idx + 1] = (self.buf[idx + 1] as f32 * inv + sg * a).round() as u8;
                self.buf[idx + 2] = (self.buf[idx + 2] as f32 * inv + sb * a).round() as u8;
                self.buf[idx + 3] = 255;
            }
            PixelOrder::Bgra => {
                self.buf[idx] = (self.buf[idx] as f32 * inv + sb * a).round() as u8;
                self.buf[idx + 1] = (self.buf[idx + 1] as f32 * inv + sg * a).round() as u8;
                self.buf[idx + 2] = (self.buf[idx + 2] as f32 * inv + sr * a).round() as u8;
                self.buf[idx + 3] = 255;
            }
        }
    }

    fn fill_rect(&mut self, r: ScreenRect, rgb: u32) {
        let left = r.x.max(self.clip.x);
        let top = r.y.max(self.clip.y);
        let right = r.right().min(self.clip.right());
        let bottom = r.bottom().min(self.clip.bottom());
        for y in top..bottom {
            for x in left..right {
                self.set_pixel(x, y, rgb);
            }
        }
    }

    fn draw_rect_outline(&mut self, r: ScreenRect, rgb: u32, thickness: i32) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        let t = thickness.max(1);
        // Top & bottom bars
        self.fill_rect(ScreenRect::new(r.x, r.y, r.width, t), rgb);
        self.fill_rect(ScreenRect::new(r.x, r.bottom() - t, r.width, t), rgb);
        // Left & right bars
        self.fill_rect(ScreenRect::new(r.x, r.y, t, r.height), rgb);
        self.fill_rect(ScreenRect::new(r.right() - t, r.y, t, r.height), rgb);
    }

    fn draw_ellipse_outline(&mut self, r: ScreenRect, rgb: u32, thickness: f32) {
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        let half_t = (thickness.max(1.0)) * 0.5;
        let cx = r.x as f32 + r.width as f32 * 0.5;
        let cy = r.y as f32 + r.height as f32 * 0.5;
        let rx = (r.width as f32 * 0.5 - half_t).max(0.5);
        let ry = (r.height as f32 * 0.5 - half_t).max(0.5);

        let pad = (half_t.ceil() as i32) + 2;
        let min_x = (r.x - pad).max(self.clip.x);
        let max_x = (r.right() + pad).min(self.clip.right() - 1);
        let min_y = (r.y - pad).max(self.clip.y);
        let max_y = (r.bottom() + pad).min(self.clip.bottom() - 1);

        let inv_rx2 = 1.0 / (rx * rx);
        let inv_ry2 = 1.0 / (ry * ry);

        for y in min_y..=max_y {
            let py = y as f32 + 0.5 - cy;
            for x in min_x..=max_x {
                let px = x as f32 + 0.5 - cx;
                let f = px * px * inv_rx2 + py * py * inv_ry2 - 1.0;
                let gx = 2.0 * px * inv_rx2;
                let gy = 2.0 * py * inv_ry2;
                let grad = (gx * gx + gy * gy).sqrt();
                let dist = if grad > 1e-4 {
                    (f / grad).abs()
                } else {
                    rx.min(ry)
                };
                let cov = (half_t + 0.5 - dist).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend_pixel(x, y, rgb, cov);
                }
            }
        }
    }

    fn draw_highlighter(
        &mut self,
        points: &[(i32, i32)],
        offset_x: i32,
        offset_y: i32,
        rgb: u32,
        thickness: f32,
        alpha: u8,
    ) {
        if points.is_empty() || alpha == 0 {
            return;
        }
        let radius = (thickness * 0.5).max(2.0);
        let pad = radius.ceil() as i32 + 2;

        let mut min_x = i32::MAX;
        let mut min_y = i32::MAX;
        let mut max_x = i32::MIN;
        let mut max_y = i32::MIN;
        for &(px, py) in points {
            let lx = px - offset_x;
            let ly = py - offset_y;
            min_x = min_x.min(lx - pad);
            min_y = min_y.min(ly - pad);
            max_x = max_x.max(lx + pad);
            max_y = max_y.max(ly + pad);
        }

        min_x = min_x.max(self.clip.x);
        min_y = min_y.max(self.clip.y);
        max_x = max_x.min(self.clip.right() - 1);
        max_y = max_y.min(self.clip.bottom() - 1);
        if min_x > max_x || min_y > max_y {
            return;
        }

        let bw = (max_x - min_x + 1) as usize;
        let bh = (max_y - min_y + 1) as usize;
        // Single-stroke coverage mask prevents overlapping segments from double-darkening.
        let mut mask = vec![0.0f32; bw * bh];

        let mut stamp_segment = |ax: f32, ay: f32, bx: f32, by: f32| {
            let seg_min_x = (ax.min(bx) - radius - 1.5).floor() as i32;
            let seg_max_x = (ax.max(bx) + radius + 1.5).ceil() as i32;
            let seg_min_y = (ay.min(by) - radius - 1.5).floor() as i32;
            let seg_max_y = (ay.max(by) + radius + 1.5).ceil() as i32;

            let sx0 = seg_min_x.max(min_x);
            let sx1 = seg_max_x.min(max_x);
            let sy0 = seg_min_y.max(min_y);
            let sy1 = seg_max_y.min(max_y);

            for y in sy0..=sy1 {
                let py = y as f32 + 0.5;
                let row = (y - min_y) as usize * bw;
                for x in sx0..=sx1 {
                    let px = x as f32 + 0.5;
                    let dist = dist_point_to_segment(px, py, ax, ay, bx, by);
                    let cov = (radius + 0.5 - dist).clamp(0.0, 1.0);
                    if cov > 0.0 {
                        let m_idx = row + (x - min_x) as usize;
                        if cov > mask[m_idx] {
                            mask[m_idx] = cov;
                        }
                    }
                }
            }
        };

        if points.len() == 1 {
            let (px, py) = points[0];
            let fx = (px - offset_x) as f32 + 0.5;
            let fy = (py - offset_y) as f32 + 0.5;
            stamp_segment(fx, fy, fx, fy);
        } else {
            for pair in points.windows(2) {
                let (ax, ay) = pair[0];
                let (bx, by) = pair[1];
                stamp_segment(
                    (ax - offset_x) as f32 + 0.5,
                    (ay - offset_y) as f32 + 0.5,
                    (bx - offset_x) as f32 + 0.5,
                    (by - offset_y) as f32 + 0.5,
                );
            }
        }

        let base_alpha = alpha as f32 / 255.0;
        for row in 0..bh {
            let y = min_y + row as i32;
            let row_off = row * bw;
            for col in 0..bw {
                let cov = mask[row_off + col];
                if cov > 0.0 {
                    self.blend_pixel(min_x + col as i32, y, rgb, cov * base_alpha);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: i32, cy: i32, radius: i32, rgb: u32) {
        let r2 = radius * radius;
        let min_x = (cx - radius).max(self.clip.x);
        let max_x = (cx + radius).min(self.clip.right() - 1);
        let min_y = (cy - radius).max(self.clip.y);
        let max_y = (cy + radius).min(self.clip.bottom() - 1);
        for y in min_y..=max_y {
            let dy = y - cy;
            for x in min_x..=max_x {
                let dx = x - cx;
                if dx * dx + dy * dy <= r2 {
                    self.set_pixel(x, y, rgb);
                }
            }
        }
    }

    fn draw_thick_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, radius: i32, rgb: u32) {
        let dx = (x1 - x0) as f32;
        let dy = (y1 - y0) as f32;
        let steps = dx.abs().max(dy.abs()).ceil() as i32;
        if steps == 0 {
            self.fill_circle(x0, y0, radius, rgb);
            return;
        }
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let px = (x0 as f32 + dx * t).round() as i32;
            let py = (y0 as f32 + dy * t).round() as i32;
            self.fill_circle(px, py, radius, rgb);
        }
    }

    fn draw_arrow(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, rgb: u32, thickness: i32) {
        let dx = (x1 - x0) as f32;
        let dy = (y1 - y0) as f32;
        let len = (dx * dx + dy * dy).sqrt();
        if len < 1.0 {
            return;
        }
        let ux = dx / len;
        let uy = dy / len;

        let head_len = (thickness as f32 * 4.8).clamp(12.0, 26.0).min(len * 0.6);
        let head_half_w = head_len * 0.45;
        let shaft_end_x = (x1 as f32 - ux * head_len * 0.7).round() as i32;
        let shaft_end_y = (y1 as f32 - uy * head_len * 0.7).round() as i32;

        let radius = (thickness + 1) / 2;
        self.draw_thick_line(x0, y0, shaft_end_x, shaft_end_y, radius, rgb);

        // Filled triangle arrowhead
        let base_x = x1 as f32 - ux * head_len;
        let base_y = y1 as f32 - uy * head_len;
        let perp_x = -uy * head_half_w;
        let perp_y = ux * head_half_w;

        let p0 = (x1 as f32, y1 as f32);
        let p1 = (base_x + perp_x, base_y + perp_y);
        let p2 = (base_x - perp_x, base_y - perp_y);
        self.fill_triangle(p0, p1, p2, rgb);
    }

    fn fill_triangle(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), rgb: u32) {
        let min_x = (p0.0.min(p1.0).min(p2.0).floor() as i32).max(self.clip.x);
        let max_x = (p0.0.max(p1.0).max(p2.0).ceil() as i32).min(self.clip.right() - 1);
        let min_y = (p0.1.min(p1.1).min(p2.1).floor() as i32).max(self.clip.y);
        let max_y = (p0.1.max(p1.1).max(p2.1).ceil() as i32).min(self.clip.bottom() - 1);

        let edge = |a: (f32, f32), b: (f32, f32), c: (f32, f32)| -> f32 {
            (c.0 - a.0) * (b.1 - a.1) - (c.1 - a.1) * (b.0 - a.0)
        };
        let area = edge(p0, p1, p2);
        if area.abs() < 1e-4 {
            return;
        }
        for y in min_y..=max_y {
            for x in min_x..=max_x {
                let pt = (x as f32 + 0.5, y as f32 + 0.5);
                let w0 = edge(p1, p2, pt);
                let w1 = edge(p2, p0, pt);
                let w2 = edge(p0, p1, pt);
                let inside = if area > 0.0 {
                    w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
                } else {
                    w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
                };
                if inside {
                    self.set_pixel(x, y, rgb);
                }
            }
        }
    }

    fn apply_mosaic_brush(&mut self, cx: i32, cy: i32, brush_radius: i32, block_size: i32) {
        let min_bx = ((cx - brush_radius).max(self.clip.x) / block_size) * block_size;
        let max_bx = (cx + brush_radius).min(self.clip.right() - 1);
        let min_by = ((cy - brush_radius).max(self.clip.y) / block_size) * block_size;
        let max_by = (cy + brush_radius).min(self.clip.bottom() - 1);

        let mut by = min_by;
        while by <= max_by {
            let mut bx = min_bx;
            while bx <= max_bx {
                let x0 = bx.max(self.clip.x);
                let y0 = by.max(self.clip.y);
                let x1 = (bx + block_size).min(self.clip.right());
                let y1 = (by + block_size).min(self.clip.bottom());
                if x1 > x0 && y1 > y0 {
                    let (mut c0, mut c1, mut c2, mut cnt) = (0u64, 0u64, 0u64, 0u64);
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let idx = ((y as usize) * (self.w as usize) + (x as usize)) * 4;
                            c0 += self.buf[idx] as u64;
                            c1 += self.buf[idx + 1] as u64;
                            c2 += self.buf[idx + 2] as u64;
                            cnt += 1;
                        }
                    }
                    if cnt > 0 {
                        let a0 = (c0 / cnt) as u8;
                        let a1 = (c1 / cnt) as u8;
                        let a2 = (c2 / cnt) as u8;
                        for y in y0..y1 {
                            for x in x0..x1 {
                                let idx = ((y as usize) * (self.w as usize) + (x as usize)) * 4;
                                self.buf[idx] = a0;
                                self.buf[idx + 1] = a1;
                                self.buf[idx + 2] = a2;
                                self.buf[idx + 3] = 255;
                            }
                        }
                    }
                }
                bx += block_size;
            }
            by += block_size;
        }
    }

    fn draw_badge_number(&mut self, cx: i32, cy: i32, number: u32, rgb: u32) {
        let text = number.to_string();
        let digits: Vec<u8> = text
            .bytes()
            .filter(|b| b.is_ascii_digit())
            .map(|b| b - b'0')
            .collect();
        if digits.is_empty() {
            return;
        }
        let scale = if digits.len() == 1 { 2 } else { 1 };
        let glyph_w = 5 * scale;
        let glyph_h = 7 * scale;
        let spacing = scale;
        let total_w = (digits.len() as i32) * glyph_w + ((digits.len() as i32) - 1) * spacing;
        let start_x = cx - total_w / 2;
        let start_y = cy - glyph_h / 2;

        for (idx, d) in digits.iter().enumerate() {
            let gx = start_x + (idx as i32) * (glyph_w + spacing);
            let bitmap = DIGIT_5X7[*d as usize];
            for (row, &bits) in bitmap.iter().enumerate() {
                for col in 0..5 {
                    if (bits & (1 << (4 - col))) != 0 {
                        self.fill_rect(
                            ScreenRect::new(
                                gx + col * scale,
                                start_y + (row as i32) * scale,
                                scale,
                                scale,
                            ),
                            rgb,
                        );
                    }
                }
            }
        }
    }

    fn draw_text(&mut self, x: i32, y: i32, text: &str, rgb: u32, font_size: u32) {
        #[cfg(target_os = "windows")]
        {
            if let Some((gw, gh, alpha_mask)) = win_text::rasterize_text_mask(text, font_size) {
                for row in 0..gh {
                    let dy = y + row as i32;
                    let row_off = row * gw;
                    for col in 0..gw {
                        let a = alpha_mask[row_off + col];
                        if a > 0 {
                            self.blend_pixel(x + col as i32, dy, rgb, a as f32 / 255.0);
                        }
                    }
                }
                return;
            }
        }

        // Fallback simple block glyph rendering for non-Windows or if GDI is unavailable
        let scale = (font_size / 8).clamp(1, 6) as i32;
        let mut cursor_x = x;
        for ch in text.chars() {
            if ch == ' ' {
                cursor_x += 4 * scale;
                continue;
            }
            if let Some(d) = ch.to_digit(10) {
                let bitmap = DIGIT_5X7[d as usize];
                for (row, &bits) in bitmap.iter().enumerate() {
                    for col in 0..5 {
                        if (bits & (1 << (4 - col))) != 0 {
                            self.fill_rect(
                                ScreenRect::new(
                                    cursor_x + col * scale,
                                    y + (row as i32) * scale,
                                    scale,
                                    scale,
                                ),
                                rgb,
                            );
                        }
                    }
                }
                cursor_x += 6 * scale;
            } else {
                // Render a compact filled glyph box as fallback
                self.fill_rect(ScreenRect::new(cursor_x, y, 4 * scale, 6 * scale), rgb);
                cursor_x += 5 * scale;
            }
        }
    }
}

#[inline]
fn dist_point_to_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let abx = bx - ax;
    let aby = by - ay;
    let apx = px - ax;
    let apy = py - ay;
    let ab_len2 = abx * abx + aby * aby;
    let t = if ab_len2 > 1e-6 {
        ((apx * abx + apy * aby) / ab_len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cx = ax + abx * t;
    let cy = ay + aby * t;
    ((px - cx) * (px - cx) + (py - cy) * (py - cy)).sqrt()
}

#[cfg(target_os = "windows")]
mod win_text {
    use std::ffi::c_void;
    use std::ptr;

    use windows::Win32::Foundation::{COLORREF, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, CreateFontW,
        DIB_RGB_COLORS, DT_CALCRECT, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, DeleteDC,
        DeleteObject, DrawTextW, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
        FONT_QUALITY, FW_SEMIBOLD, GdiFlush, GetDC, ReleaseDC, SelectObject, SetBkMode,
        SetTextColor, TRANSPARENT,
    };
    use windows::core::w;

    /// Rasterize UTF-8 `text` with `Microsoft YaHei UI` into an antialiased 8-bit alpha mask.
    pub fn rasterize_text_mask(text: &str, font_size: u32) -> Option<(usize, usize, Vec<u8>)> {
        if text.is_empty() {
            return None;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return None;
        }

        unsafe {
            let screen_dc = GetDC(None);
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return None;
            }

            let font = CreateFontW(
                -(font_size as i32),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(1),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(4), // ANTIALIASED_QUALITY (clean grayscale coverage, no subpixel fringe)
                0,
                w!("Microsoft YaHei UI"),
            );
            let old_font = SelectObject(mem_dc, font.into());

            let mut calc_rc = RECT::default();
            let _ = DrawTextW(
                mem_dc,
                &mut wide,
                &mut calc_rc,
                DT_SINGLELINE | DT_LEFT | DT_TOP | DT_NOPREFIX | DT_CALCRECT,
            );
            let gw = (calc_rc.right - calc_rc.left + 6).clamp(1, 4096) as usize;
            let gh = (calc_rc.bottom - calc_rc.top + 6).clamp(1, 1024) as usize;

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: gw as i32,
                    biHeight: -(gh as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = ptr::null_mut();
            let Ok(hbm) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                SelectObject(mem_dc, old_font);
                let _ = DeleteObject(font.into());
                let _ = DeleteDC(mem_dc);
                ReleaseDC(None, screen_dc);
                return None;
            };
            let old_bm = SelectObject(mem_dc, hbm.into());

            // Clear DIB to pure black
            if !bits.is_null() {
                ptr::write_bytes(bits as *mut u8, 0, gw * gh * 4);
            }

            SetBkMode(mem_dc, TRANSPARENT);
            SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
            let mut draw_rc = RECT {
                left: 2,
                top: 2,
                right: gw as i32,
                bottom: gh as i32,
            };
            let _ = DrawTextW(
                mem_dc,
                &mut wide,
                &mut draw_rc,
                DT_SINGLELINE | DT_LEFT | DT_TOP | DT_NOPREFIX,
            );
            let _ = GdiFlush();

            let mut mask = vec![0u8; gw * gh];
            if !bits.is_null() {
                let raw = std::slice::from_raw_parts(bits as *const u8, gw * gh * 4);
                for i in 0..(gw * gh) {
                    let b = raw[i * 4] as u16;
                    let g = raw[i * 4 + 1] as u16;
                    let r = raw[i * 4 + 2] as u16;
                    mask[i] = ((r + g + b) / 3) as u8;
                }
            }

            SelectObject(mem_dc, old_bm);
            SelectObject(mem_dc, old_font);
            let _ = DeleteObject(hbm.into());
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            Some((gw, gh, mask))
        }
    }
}

/// Compact 5×7 pixel bitmap font for digits 0..=9 used inside `StepBadge`.
const DIGIT_5X7: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110], // 0
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110], // 1
    [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111], // 2
    [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110], // 3
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010], // 4
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110], // 5
    [0b01110, 0b10000, 0b11110, 0b10001, 0b10001, 0b10001, 0b01110], // 6
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000], // 7
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110], // 8
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100], // 9
];
