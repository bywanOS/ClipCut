//! Cursor detection in decoded frames, for the Cursor 9:16 format and
//! Auto mode's dynamic screen focus.
//!
//! Screen recordings carry the operating system's arrow cursor baked
//! into the pixels: a small white arrowhead with a dark outline. The
//! detector looks for exactly that shape — a compact near-white blob
//! whose bounding box is taller than wide, fills only part of its box
//! (a triangle, not a rectangle) and is ringed by dark outline pixels.
//! White UI panels and text fail one of those checks (too big, fills
//! its box, or no dark ring). When the shape is not found — a dark
//! cursor theme, a hand/beam cursor — a motion fallback reports the
//! centroid of the small region that changed between two frames, which
//! on a mostly static screen is the cursor moving.
//!
//! Everything here is a pure function on pixel buffers so it can be
//! tested on synthetic frames.

/// A detected cursor: the tip position in frame pixels, and how sure
/// the detector is (0..=1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CursorHit {
    /// Tip x in frame pixels.
    pub x: f32,
    /// Tip y in frame pixels.
    pub y: f32,
    /// Confidence 0..=1; shape hits score higher than motion hits.
    pub confidence: f32,
}

fn luma(pixel: &[u8]) -> u32 {
    (u32::from(pixel[0]) * 299 + u32::from(pixel[1]) * 587 + u32::from(pixel[2]) * 114) / 1000
}

/// Near-white and near-neutral: the arrow's fill.
fn is_cursor_white(pixel: &[u8]) -> bool {
    let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
    r >= 232 && g >= 232 && b >= 232 && r.max(g).max(b) - r.min(g).min(b) <= 18
}

/// Near-black: the arrow's outline.
fn is_cursor_dark(pixel: &[u8]) -> bool {
    luma(pixel) <= 72
}

/// Find the standard arrow cursor in an RGBA frame. Returns the tip
/// (top-left of the arrowhead) or `None` when no blob looks like one.
pub fn detect_cursor(rgba: &[u8], width: u32, height: u32) -> Option<CursorHit> {
    detect_cursor_channels(rgba, width, height, 4)
}

/// [`detect_cursor`] on an RGB24 frame.
pub fn detect_cursor_rgb(rgb: &[u8], width: u32, height: u32) -> Option<CursorHit> {
    detect_cursor_channels(rgb, width, height, 3)
}

fn detect_cursor_channels(
    pixels: &[u8],
    width: u32,
    height: u32,
    channels: usize,
) -> Option<CursorHit> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || pixels.len() < w * h * channels {
        return None;
    }
    let at = |x: usize, y: usize| &pixels[(y * w + x) * channels..(y * w + x) * channels + 3];
    // Cursor size scales with the frame: at the 640px-wide tracking
    // decode the arrow is roughly 8-20px tall; at full HD, 16-48px.
    let scale = (width as f32 / 640.0).clamp(0.6, 4.0);
    let min_h = (7.0 * scale).max(5.0);
    let max_h = 34.0 * scale;
    let max_w = 26.0 * scale;
    let max_area = (700.0 * scale * scale) as usize;

    let mut visited = vec![false; w * h];
    let mut best: Option<CursorHit> = None;
    let mut stack: Vec<(usize, usize)> = Vec::new();
    for start_y in 0..h {
        for start_x in 0..w {
            if visited[start_y * w + start_x] || !is_cursor_white(at(start_x, start_y)) {
                continue;
            }
            // Flood-fill one white component.
            let mut area = 0usize;
            let (mut min_x, mut min_y) = (start_x, start_y);
            let (mut max_x, mut max_y) = (start_x, start_y);
            let mut tip = (start_x, start_y);
            stack.clear();
            stack.push((start_x, start_y));
            visited[start_y * w + start_x] = true;
            let mut members: Vec<(usize, usize)> = Vec::new();
            while let Some((x, y)) = stack.pop() {
                area += 1;
                if area > max_area {
                    break;
                }
                members.push((x, y));
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                if y < tip.1 || (y == tip.1 && x < tip.0) {
                    tip = (x, y);
                }
                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx < w && ny < h && !visited[ny * w + nx] && is_cursor_white(at(nx, ny)) {
                        visited[ny * w + nx] = true;
                        stack.push((nx, ny));
                    }
                }
            }
            if area > max_area || area < 12 {
                continue;
            }
            let box_w = (max_x - min_x + 1) as f32;
            let box_h = (max_y - min_y + 1) as f32;
            if box_h < min_h || box_h > max_h || box_w > max_w || box_w < 4.0 {
                continue;
            }
            // An arrowhead is a triangle: taller than wide (or close),
            // filling roughly a third to two thirds of its box. A white
            // panel fills ~all of it; a text glyph is far smaller.
            let fill = area as f32 / (box_w * box_h);
            if !(0.28..=0.78).contains(&fill) || box_h < box_w * 0.8 {
                continue;
            }
            // The outline: dark pixels touching the white blob. Count
            // the share of boundary neighbours that are dark.
            let (mut boundary, mut dark) = (0usize, 0usize);
            for &(x, y) in &members {
                for (nx, ny) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if nx >= w || ny >= h || is_cursor_white(at(nx, ny)) {
                        continue;
                    }
                    boundary += 1;
                    if is_cursor_dark(at(nx, ny)) {
                        dark += 1;
                    }
                }
            }
            if boundary == 0 {
                continue;
            }
            let ring = dark as f32 / boundary as f32;
            if ring < 0.3 {
                continue;
            }
            // Prefer a strong dark ring and a classic arrow size.
            let size_score = 1.0 - ((box_h / scale - 16.0).abs() / 22.0).clamp(0.0, 1.0);
            let confidence = (0.45 * ring + 0.35 * size_score + 0.2).clamp(0.0, 1.0);
            let hit = CursorHit {
                // The tip is the outline point just above-left of the
                // white fill's topmost pixel.
                x: (tip.0 as f32 - 1.0).max(0.0),
                y: (tip.1 as f32 - 1.0).max(0.0),
                confidence,
            };
            if best.is_none_or(|current| hit.confidence > current.confidence) {
                best = Some(hit);
            }
        }
    }
    best
}

/// Motion fallback: the centroid of the region that changed between
/// two RGBA frames, when that region is small and compact (a moving
/// cursor on a mostly static screen). Large changes — scrolling, a
/// cut, video playback — return `None`.
pub fn detect_cursor_motion(
    previous: &[u8],
    current: &[u8],
    width: u32,
    height: u32,
) -> Option<CursorHit> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || previous.len() < w * h * 4 || current.len() < w * h * 4 {
        return None;
    }
    let scale = (width as f32 / 640.0).clamp(0.6, 4.0);
    let max_changed = (900.0 * scale * scale) as usize;
    let (mut count, mut sum_x, mut sum_y) = (0usize, 0f64, 0f64);
    let (mut min_x, mut min_y) = (usize::MAX, usize::MAX);
    let (mut max_x, mut max_y) = (0usize, 0usize);
    for y in 0..h {
        for x in 0..w {
            let index = (y * w + x) * 4;
            let delta = (0..3)
                .map(|channel| {
                    i32::from(current[index + channel]) - i32::from(previous[index + channel])
                })
                .map(i32::abs)
                .max()
                .unwrap_or(0);
            if delta > 48 {
                count += 1;
                if count > max_changed {
                    return None;
                }
                sum_x += x as f64;
                sum_y += y as f64;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    if count < 8 {
        return None;
    }
    let box_w = (max_x - min_x + 1) as f32;
    let box_h = (max_y - min_y + 1) as f32;
    // A cursor hop between samples can stretch the box, but not across
    // the whole screen.
    if box_w > 140.0 * scale || box_h > 140.0 * scale {
        return None;
    }
    Some(CursorHit {
        x: (sum_x / count as f64) as f32,
        y: (sum_y / count as f64) as f32,
        confidence: 0.35,
    })
}

/// Edge/text density of an RGBA frame, 0..=1: the share of sampled
/// pixels whose luma jumps sharply from their right or below
/// neighbour. Screen content (text, UI) is dense with edges; a camera
/// picture of a person is comparatively smooth. Used by the Auto
/// layout analysis.
pub fn edge_density(rgba: &[u8], width: u32, height: u32) -> f32 {
    let (w, h) = (width as usize, height as usize);
    if w < 4 || h < 4 || rgba.len() < w * h * 4 {
        return 0.0;
    }
    let step = (w / 320).max(1);
    let (mut edges, mut sampled) = (0usize, 0usize);
    let mut y = 0;
    while y + step < h {
        let mut x = 0;
        while x + step < w {
            let here = luma(&rgba[(y * w + x) * 4..]);
            let right = luma(&rgba[(y * w + x + step) * 4..]);
            let below = luma(&rgba[((y + step) * w + x) * 4..]);
            sampled += 1;
            if here.abs_diff(right) > 42 || here.abs_diff(below) > 42 {
                edges += 1;
            }
            x += step;
        }
        y += step;
    }
    if sampled == 0 {
        0.0
    } else {
        edges as f32 / sampled as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 640;
    const H: u32 = 360;

    fn blank(red: u8, green: u8, blue: u8) -> Vec<u8> {
        let mut frame = vec![0u8; (W * H * 4) as usize];
        for pixel in frame.chunks_exact_mut(4) {
            pixel[0] = red;
            pixel[1] = green;
            pixel[2] = blue;
            pixel[3] = 255;
        }
        frame
    }

    fn set(frame: &mut [u8], x: u32, y: u32, rgb: (u8, u8, u8)) {
        let index = ((y * W + x) * 4) as usize;
        frame[index] = rgb.0;
        frame[index + 1] = rgb.1;
        frame[index + 2] = rgb.2;
        frame[index + 3] = 255;
    }

    /// Draw the classic arrow: white triangle with a dark outline and
    /// a tail, tip at (tip_x, tip_y). 18px tall at this scale.
    fn draw_arrow(frame: &mut [u8], tip_x: u32, tip_y: u32) {
        // Outline pass, one pixel larger than the fill.
        for row in 0..19u32 {
            let width = if row < 13 { row * 11 / 13 + 2 } else { 6 };
            for col in 0..width {
                set(frame, tip_x + col, tip_y + row, (10, 10, 10));
            }
        }
        for row in 1..18u32 {
            let width = if row < 13 { (row - 1) * 10 / 13 + 1 } else { 4 };
            for col in 1..=width {
                set(frame, tip_x + col, tip_y + row, (252, 252, 252));
            }
        }
    }

    #[test]
    fn finds_the_arrow_near_its_tip() {
        let mut frame = blank(96, 110, 130);
        draw_arrow(&mut frame, 300, 150);
        let hit = detect_cursor(&frame, W, H).expect("arrow found");
        assert!((hit.x - 300.0).abs() <= 3.0, "x={}", hit.x);
        assert!((hit.y - 150.0).abs() <= 3.0, "y={}", hit.y);
        assert!(hit.confidence > 0.4);
    }

    #[test]
    fn blank_and_panel_frames_have_no_cursor() {
        assert_eq!(detect_cursor(&blank(96, 110, 130), W, H), None);
        assert_eq!(detect_cursor(&blank(250, 250, 250), W, H), None);
        // A white UI panel: fills its box, far too big.
        let mut frame = blank(40, 40, 46);
        for y in 40..200 {
            for x in 40..320 {
                set(&mut frame, x, y, (255, 255, 255));
            }
        }
        assert_eq!(detect_cursor(&frame, W, H), None);
        // A small white square button: fills its box.
        let mut frame = blank(40, 40, 46);
        for y in 100..116 {
            for x in 100..116 {
                set(&mut frame, x, y, (255, 255, 255));
            }
        }
        assert_eq!(detect_cursor(&frame, W, H), None);
    }

    #[test]
    fn rgb_frames_work_too() {
        let mut rgba = blank(80, 90, 100);
        draw_arrow(&mut rgba, 120, 80);
        let rgb: Vec<u8> = rgba
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        let hit = detect_cursor_rgb(&rgb, W, H).expect("arrow found in rgb");
        assert!((hit.x - 120.0).abs() <= 3.0);
        assert!((hit.y - 80.0).abs() <= 3.0);
    }

    #[test]
    fn motion_fallback_finds_a_moved_blob_and_rejects_a_cut() {
        let before = blank(60, 60, 66);
        let mut after = before.clone();
        draw_arrow(&mut after, 200, 120);
        let hit = detect_cursor_motion(&before, &after, W, H).expect("motion found");
        assert!((hit.x - 204.0).abs() <= 8.0, "x={}", hit.x);
        assert!((hit.y - 128.0).abs() <= 8.0, "y={}", hit.y);
        // Identical frames: nothing moved.
        assert_eq!(detect_cursor_motion(&before, &before, W, H), None);
        // A whole-frame change is a cut, not a cursor.
        let cut = blank(220, 220, 220);
        assert_eq!(detect_cursor_motion(&before, &cut, W, H), None);
    }

    #[test]
    fn edge_density_separates_text_from_a_smooth_picture() {
        let smooth = blank(120, 130, 140);
        assert!(edge_density(&smooth, W, H) < 0.01);
        // Text-like stripes.
        let mut text = blank(245, 245, 245);
        for y in (20..340).step_by(14) {
            for x in (20..620).step_by(9) {
                for dy in 0..8 {
                    for dx in 0..5 {
                        set(&mut text, x + dx, y + dy, (20, 20, 20));
                    }
                }
            }
        }
        assert!(edge_density(&text, W, H) > 0.15);
    }
}
