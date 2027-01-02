//! Pure-Rust 2x supersampled RGBA renderer for the color-coded right-to-left bottom keybar.

use std::collections::HashMap;
use std::path::PathBuf;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};

use crate::events::{CoalescedEvent, EventKind, KeyEvent, coalesce_until};

#[derive(Clone, Copy)]
struct Color {
    red: u8,
    green: u8,
    blue: u8,
    alpha: u8,
}

impl Color {
    const fn rgba(red: u8, green: u8, blue: u8, alpha: u8) -> Self {
        Self {
            red,
            green,
            blue,
            alpha,
        }
    }
}

const BACKGROUND: Color = Color::rgba(22, 22, 30, 255);
const TOP_BORDER: Color = Color::rgba(65, 72, 104, 255);
const KEYCAP_FILL: Color = Color::rgba(36, 40, 59, 255);
const KEYCAP_LIP: Color = Color::rgba(18, 20, 30, 235);
const TRAIL_FILL: Color = Color::rgba(32, 36, 54, 245);
const TYPED_FRESH_FILL: Color = Color::rgba(36, 54, 48, 255);
const TYPED_REST_FILL: Color = Color::rgba(28, 40, 38, 255);
const TEXT_BRIGHT: Color = Color::rgba(248, 250, 255, 255);
const PLUS_COLOR: Color = Color::rgba(169, 177, 214, 255);
const REPEAT_COLOR: Color = Color::rgba(224, 175, 104, 255);

const ACCENT_CHORD: (u8, u8, u8) = (187, 154, 247);
const ACCENT_KEY: (u8, u8, u8) = (122, 162, 247);
const ACCENT_TYPED: (u8, u8, u8) = (158, 206, 106);

fn accent_for(kind: EventKind) -> (u8, u8, u8) {
    match kind {
        EventKind::Chord => ACCENT_CHORD,
        EventKind::Key => ACCENT_KEY,
        EventKind::Typed => ACCENT_TYPED,
    }
}

struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, fill: Color) -> Self {
        let mut pixels = vec![0u8; width * height * 4];
        for chunk in pixels.as_chunks_mut::<4>().0 {
            chunk[0] = fill.red;
            chunk[1] = fill.green;
            chunk[2] = fill.blue;
            chunk[3] = fill.alpha;
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    fn blend_pixel(&mut self, x: isize, y: isize, color: Color, coverage: f32) {
        if x < 0 || y < 0 || (x as usize) >= self.width || (y as usize) >= self.height {
            return;
        }
        let source_alpha = (color.alpha as f32 / 255.0) * coverage.clamp(0.0, 1.0);
        if source_alpha <= 0.0 {
            return;
        }
        let offset = ((y as usize) * self.width + (x as usize)) * 4;
        let inverse = 1.0 - source_alpha;
        let dest_alpha = self.pixels[offset + 3] as f32 / 255.0;
        let out_alpha = source_alpha + dest_alpha * inverse;
        if out_alpha <= 0.0 {
            return;
        }
        self.pixels[offset] = ((color.red as f32 * source_alpha
            + self.pixels[offset] as f32 * dest_alpha * inverse)
            / out_alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        self.pixels[offset + 1] = ((color.green as f32 * source_alpha
            + self.pixels[offset + 1] as f32 * dest_alpha * inverse)
            / out_alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        self.pixels[offset + 2] = ((color.blue as f32 * source_alpha
            + self.pixels[offset + 2] as f32 * dest_alpha * inverse)
            / out_alpha)
            .round()
            .clamp(0.0, 255.0) as u8;
        self.pixels[offset + 3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    }

    fn fill_rect(&mut self, x: isize, y: isize, width: isize, height: isize, color: Color) {
        let x_start = x.max(0);
        let y_start = y.max(0);
        let x_end = (x + width).min(self.width as isize);
        let y_end = (y + height).min(self.height as isize);
        for py in y_start..y_end {
            for px in x_start..x_end {
                self.blend_pixel(px, py, color, 1.0);
            }
        }
    }

    /// Anti-aliased rounded rectangle with optional border, using signed distance fields.
    #[allow(clippy::too_many_arguments)]
    fn rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        fill: Color,
        border: Option<(Color, f32)>,
    ) {
        let half_w = width * 0.5;
        let half_h = height * 0.5;
        let center_x = x + half_w;
        let center_y = y + half_h;
        let clamped_radius = radius.min(half_w).min(half_h);
        let inner_x = half_w - clamped_radius;
        let inner_y = half_h - clamped_radius;

        let min_x = (x.floor() as isize - 1).max(0);
        let max_x = ((x + width).ceil() as isize + 1).min(self.width as isize);
        let min_y = (y.floor() as isize - 1).max(0);
        let max_y = ((y + height).ceil() as isize + 1).min(self.height as isize);

        for py in min_y..max_y {
            let dy = ((py as f32 + 0.5) - center_y).abs() - inner_y;
            for px in min_x..max_x {
                let dx = ((px as f32 + 0.5) - center_x).abs() - inner_x;
                let outside =
                    (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - clamped_radius;
                let outer_coverage = (0.5 - outside).clamp(0.0, 1.0);
                if outer_coverage <= 0.0 {
                    continue;
                }
                if let Some((border_color, stroke_width)) = border {
                    let inner_coverage = (0.5 - (outside + stroke_width)).clamp(0.0, 1.0);
                    if inner_coverage > 0.0 {
                        self.blend_pixel(px, py, fill, inner_coverage);
                    }
                    let ring_coverage = (outer_coverage - inner_coverage).max(0.0);
                    if ring_coverage > 0.0 {
                        self.blend_pixel(px, py, border_color, ring_coverage);
                    }
                } else {
                    self.blend_pixel(px, py, fill, outer_coverage);
                }
            }
        }
    }

    fn draw_text(
        &mut self,
        font: &FontArc,
        scale: PxScale,
        text: &str,
        origin_x: f32,
        baseline_y: f32,
        color: Color,
    ) {
        let scaled = font.as_scaled(scale);
        let mut cursor_x = origin_x;
        let mut previous = None;
        for character in text.chars() {
            let glyph_id = font.glyph_id(character);
            if let Some(previous_id) = previous {
                cursor_x += scaled.kern(previous_id, glyph_id);
            }
            let glyph = glyph_id.with_scale_and_position(scale, point(cursor_x, baseline_y));
            if let Some(outlined) = font.outline_glyph(glyph) {
                let bounds = outlined.px_bounds();
                outlined.draw(|gx, gy, coverage| {
                    self.blend_pixel(
                        bounds.min.x as isize + gx as isize,
                        bounds.min.y as isize + gy as isize,
                        color,
                        coverage,
                    );
                });
            }
            cursor_x += scaled.h_advance(glyph_id);
            previous = Some(glyph_id);
        }
    }

    /// 2x box-filter downsample from `(2 * target_width, 2 * target_height)` to `(target_width, target_height)`.
    fn downsample_2x(&self) -> Vec<u8> {
        let target_width = self.width / 2;
        let target_height = self.height / 2;
        let mut output = vec![0u8; target_width * target_height * 4];
        for ty in 0..target_height {
            let sy = ty * 2;
            for tx in 0..target_width {
                let sx = tx * 2;
                let mut sums = [0u32; 4];
                for dy in 0..2 {
                    for dx in 0..2 {
                        let source_offset = ((sy + dy) * self.width + (sx + dx)) * 4;
                        for (channel, total) in sums.iter_mut().enumerate() {
                            *total += self.pixels[source_offset + channel] as u32;
                        }
                    }
                }
                let destination_offset = (ty * target_width + tx) * 4;
                for (channel, total) in sums.iter().enumerate() {
                    output[destination_offset + channel] = (*total / 4) as u8;
                }
            }
        }
        output
    }
}

fn measure_text_width(font: &FontArc, scale: PxScale, text: &str) -> f32 {
    let scaled = font.as_scaled(scale);
    let mut width = 0.0f32;
    let mut previous = None;
    for character in text.chars() {
        let glyph_id = font.glyph_id(character);
        if let Some(previous_id) = previous {
            width += scaled.kern(previous_id, glyph_id);
        }
        width += scaled.h_advance(glyph_id);
        previous = Some(glyph_id);
    }
    width
}

fn load_system_mono_fonts() -> Result<(FontArc, FontArc), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut bold_candidates = Vec::new();
    let mut regular_candidates = Vec::new();
    if let Some(home_dir) = home {
        bold_candidates.push(home_dir.join("Library/Fonts/MesloLGS NF Bold.ttf"));
        regular_candidates.push(home_dir.join("Library/Fonts/MesloLGS NF Regular.ttf"));
    }
    for path in [
        "/Library/Fonts/MesloLGS NF Bold.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationMono-Bold.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono-Bold.ttf",
    ] {
        bold_candidates.push(PathBuf::from(path));
    }
    for path in [
        "/Library/Fonts/MesloLGS NF Regular.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
        "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
        "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    ] {
        regular_candidates.push(PathBuf::from(path));
    }

    let load_first = |candidates: &[PathBuf]| -> Option<FontArc> {
        for candidate in candidates {
            if let Ok(bytes) = std::fs::read(candidate)
                && let Ok(font) = FontArc::try_from_vec(bytes)
            {
                return Some(font);
            }
        }
        None
    };

    let bold = load_first(&bold_candidates)
        .ok_or_else(|| "cannot find a system monospace font (tried MesloLGS NF, SFNSMono, Menlo, DejaVuSansMono)".to_owned())?;
    let regular = load_first(&regular_candidates).unwrap_or_else(|| bold.clone());
    Ok((bold, regular))
}

#[derive(Hash, PartialEq, Eq)]
struct FrameCacheKey {
    grouped_count: usize,
    latest_repeat: usize,
    is_fresh: bool,
    visible_typed: String,
    typing_active: bool,
}

/// Stateful, frame-cached keybar renderer producing raw RGBA bytes of size `width * bar_height * 4`.
pub struct KeybarRenderer {
    events: Vec<KeyEvent>,
    width: usize,
    bar_height: usize,
    font_bold: FontArc,
    font_regular: FontArc,
    cache: HashMap<FrameCacheKey, Vec<u8>>,
}

impl KeybarRenderer {
    pub fn new(events: Vec<KeyEvent>, width: u32, bar_height: u32) -> Result<Self, String> {
        let (font_bold, font_regular) = load_system_mono_fonts()?;
        Ok(Self {
            events,
            width: width as usize,
            bar_height: bar_height as usize,
            font_bold,
            font_regular,
            cache: HashMap::new(),
        })
    }

    pub fn render_frame(&mut self, timestamp_seconds: f64) -> Vec<u8> {
        let grouped = coalesce_until(&self.events, timestamp_seconds);
        let cache_key = if let Some(current) = grouped.last() {
            let is_fresh = (timestamp_seconds - current.latest.end_seconds).max(0.0) < 0.75;
            let (visible_typed, typing_active) = if current.latest.kind == EventKind::Typed {
                current.latest.progressive_text(timestamp_seconds)
            } else {
                (String::new(), false)
            };
            FrameCacheKey {
                grouped_count: grouped.len(),
                latest_repeat: current.repeat_count,
                is_fresh,
                visible_typed,
                typing_active,
            }
        } else {
            FrameCacheKey {
                grouped_count: 0,
                latest_repeat: 0,
                is_fresh: false,
                visible_typed: String::new(),
                typing_active: false,
            }
        };

        if let Some(cached) = self.cache.get(&cache_key) {
            return cached.clone();
        }

        let rendered = self.draw_bar(&grouped, timestamp_seconds);
        self.cache.insert(cache_key, rendered.clone());
        rendered
    }

    fn draw_bar(&self, grouped: &[CoalescedEvent], timestamp_seconds: f64) -> Vec<u8> {
        let unit = self.bar_height as f32 / 64.0;
        let scaled = |value: f32| (value * unit).max(1.0);

        let supersampled_width = self.width * 2;
        let supersampled_height = self.bar_height * 2;
        let mut canvas = Canvas::new(supersampled_width, supersampled_height, BACKGROUND);
        canvas.fill_rect(
            0,
            0,
            supersampled_width as isize,
            scaled(2.0).round() as isize,
            TOP_BORDER,
        );

        let Some(current) = grouped.last() else {
            return canvas.downsample_2x();
        };
        let history = &grouped[..grouped.len() - 1];

        let scale_tag = PxScale::from(scaled(26.0));
        let scale_key = PxScale::from(scaled(36.0));
        let scale_trail = PxScale::from(scaled(27.0));
        let scale_separator = PxScale::from(scaled(28.0));

        let key_height = scaled(78.0);
        let key_y = (supersampled_height as f32 - key_height) * 0.5;
        let pad_x = scaled(24.0);
        let margin_x = scaled(36.0);

        let event = &current.latest;
        let repeat = current.repeat_count;
        let is_fresh = (timestamp_seconds - event.end_seconds).max(0.0) < 0.75;
        let (accent_r, accent_g, accent_b) = accent_for(event.kind);
        let accent_color = Color::rgba(accent_r, accent_g, accent_b, 255);

        // Measure the active block anchored on the far right.
        let mut active_width = 0.0f32;
        let typed_display = if event.kind == EventKind::Typed {
            let (visible, active) = event.progressive_text(timestamp_seconds);
            let shown = if active {
                format!("{visible}|")
            } else {
                visible
            };
            let text_width = measure_text_width(&self.font_bold, scale_key, &shown);
            active_width = text_width + pad_x * 2.0;
            Some(shown)
        } else {
            for (index, key_label) in event.keys.iter().enumerate() {
                if index > 0 {
                    active_width +=
                        measure_text_width(&self.font_bold, scale_tag, "+") + scaled(16.0);
                }
                let text_width = measure_text_width(&self.font_bold, scale_key, key_label);
                active_width += (text_width + pad_x * 2.0).max(key_height);
            }
            if repeat > 1 {
                let repeat_text = format!("x{repeat}");
                active_width +=
                    measure_text_width(&self.font_bold, scale_tag, &repeat_text) + scaled(14.0);
            }
            None
        };

        let active_x = supersampled_width as f32 - margin_x - active_width;
        let mut cursor_x = active_x;

        if let Some(shown_text) = typed_display {
            let fill = if is_fresh {
                TYPED_FRESH_FILL
            } else {
                TYPED_REST_FILL
            };
            let stroke = if is_fresh { scaled(4.0) } else { scaled(3.0) };
            canvas.rounded_rect(
                cursor_x,
                key_y,
                active_width,
                key_height,
                scaled(12.0),
                fill,
                Some((accent_color, stroke)),
            );
            let metrics = self.font_bold.as_scaled(scale_key);
            let baseline_y = key_y + (key_height + metrics.ascent() + metrics.descent()) * 0.5;
            canvas.draw_text(
                &self.font_bold,
                scale_key,
                &shown_text,
                cursor_x + pad_x,
                baseline_y,
                TEXT_BRIGHT,
            );
        } else {
            let key_metrics = self.font_bold.as_scaled(scale_key);
            let key_baseline =
                key_y + (key_height + key_metrics.ascent() + key_metrics.descent()) * 0.5;
            let tag_metrics = self.font_bold.as_scaled(scale_tag);
            let tag_baseline =
                key_y + (key_height + tag_metrics.ascent() + tag_metrics.descent()) * 0.5;

            for (index, key_label) in event.keys.iter().enumerate() {
                if index > 0 {
                    let plus_width = measure_text_width(&self.font_bold, scale_tag, "+");
                    canvas.draw_text(
                        &self.font_bold,
                        scale_tag,
                        "+",
                        cursor_x + scaled(8.0),
                        tag_baseline,
                        PLUS_COLOR,
                    );
                    cursor_x += plus_width + scaled(16.0);
                }
                let text_width = measure_text_width(&self.font_bold, scale_key, key_label);
                let cap_width = (text_width + pad_x * 2.0).max(key_height);
                canvas.rounded_rect(
                    cursor_x,
                    key_y + scaled(4.0),
                    cap_width,
                    key_height,
                    scaled(12.0),
                    KEYCAP_LIP,
                    None,
                );
                canvas.rounded_rect(
                    cursor_x,
                    key_y,
                    cap_width,
                    key_height,
                    scaled(12.0),
                    KEYCAP_FILL,
                    Some((accent_color, scaled(3.0))),
                );
                let text_x = cursor_x + (cap_width - text_width) * 0.5;
                canvas.draw_text(
                    &self.font_bold,
                    scale_key,
                    key_label,
                    text_x,
                    key_baseline,
                    TEXT_BRIGHT,
                );
                cursor_x += cap_width;
            }
            if repeat > 1 {
                let repeat_text = format!("x{repeat}");
                canvas.draw_text(
                    &self.font_bold,
                    scale_tag,
                    &repeat_text,
                    cursor_x + scaled(12.0),
                    tag_baseline,
                    REPEAT_COLOR,
                );
            }
        }

        // Draw chronological history flowing directly left from the active block across full width.
        if !history.is_empty() {
            let pill_height = scaled(56.0);
            let pill_y = (supersampled_height as f32 - pill_height) * 0.5;
            let trail_metrics = self.font_bold.as_scaled(scale_trail);
            let trail_baseline =
                pill_y + (pill_height + trail_metrics.ascent() + trail_metrics.descent()) * 0.5;
            let sep_metrics = self.font_regular.as_scaled(scale_separator);
            let sep_baseline =
                (supersampled_height as f32 + sep_metrics.ascent() + sep_metrics.descent()) * 0.5;
            let sep_glyph = ">";
            let sep_width = measure_text_width(&self.font_regular, scale_separator, sep_glyph);

            let mut right_x = active_x - scaled(22.0) - sep_width;
            if right_x > margin_x {
                canvas.draw_text(
                    &self.font_regular,
                    scale_separator,
                    sep_glyph,
                    right_x,
                    sep_baseline,
                    Color::rgba(130, 142, 185, 235),
                );
            }
            right_x -= scaled(20.0);

            for (age_index, item) in history.iter().rev().enumerate() {
                let label = if item.repeat_count > 1 {
                    format!("{} x{}", item.trail_label, item.repeat_count)
                } else {
                    item.trail_label.clone()
                };
                let text_width = measure_text_width(&self.font_bold, scale_trail, &label);
                let pill_width = text_width + scaled(26.0);
                let separator_cost = if age_index > 0 {
                    sep_width + scaled(22.0)
                } else {
                    0.0
                };
                if right_x - pill_width - separator_cost < margin_x {
                    break;
                }
                if age_index > 0 {
                    right_x -= sep_width + scaled(22.0);
                    canvas.draw_text(
                        &self.font_regular,
                        scale_separator,
                        sep_glyph,
                        right_x + scaled(11.0),
                        sep_baseline,
                        Color::rgba(98, 108, 148, 200),
                    );
                }
                right_x -= pill_width;
                let (item_r, item_g, item_b) = accent_for(item.kind);
                let fade_step = age_index.min(6) as u8;
                let border_alpha = 195u8.saturating_sub(fade_step * 12).max(120);
                let text_alpha = 240u8.saturating_sub(fade_step * 8).max(190);
                canvas.rounded_rect(
                    right_x,
                    pill_y,
                    pill_width,
                    pill_height,
                    scaled(9.0),
                    TRAIL_FILL,
                    Some((
                        Color::rgba(item_r, item_g, item_b, border_alpha),
                        scaled(2.0),
                    )),
                );
                let text_x = right_x + (pill_width - text_width) * 0.5;
                canvas.draw_text(
                    &self.font_bold,
                    scale_trail,
                    &label,
                    text_x,
                    trail_baseline,
                    Color::rgba(206, 214, 244, text_alpha),
                );
            }
        }

        canvas.downsample_2x()
    }
}
