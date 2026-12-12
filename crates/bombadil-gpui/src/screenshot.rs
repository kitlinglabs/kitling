//! Offscreen PNG encoding, native sheet compositing, and 2×2 contact-sheet stitching.

use crate::error::DriverError;
use image::{ImageEncoder as _, Rgba, RgbaImage, codecs::png::PngEncoder, imageops};

/// Encodes `image` as PNG bytes in memory.
///
/// # Errors
///
/// Returns [`DriverError::EncodeImage`] if PNG encoding fails.
pub fn encode_png(image: &RgbaImage) -> Result<Vec<u8>, DriverError> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(DriverError::EncodeImage)?;
    Ok(bytes)
}

/// Downscales `image` by `factor` (e.g. `2.0` for 2× Retina → 1× logical pixels) using a triangle
/// filter when `factor > 1.0`.
#[must_use]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "bounded positive pixel dimensions scaled by a positive factor"
)]
pub fn downscale_logical(image: &RgbaImage, scale_factor: f32) -> RgbaImage {
    if scale_factor <= 1.05 || image.width() == 0 || image.height() == 0 {
        return image.clone();
    }
    let width = ((image.width() as f32) / scale_factor).round().max(1.0) as u32;
    let height = ((image.height() as f32) / scale_factor).round().max(1.0) as u32;
    imageops::resize(image, width, height, imageops::FilterType::Triangle)
}

/// Four frames of a single UI state arranged into a 2×2 contact sheet:
/// top row = light (`regular`, `compact`), bottom row = dark (`regular`, `compact`).
#[derive(Clone, Debug)]
pub struct ContactSheetFrames {
    pub light_regular: RgbaImage,
    pub light_compact: RgbaImage,
    pub dark_regular: RgbaImage,
    pub dark_compact: RgbaImage,
}

const GUTTER: u32 = 16;
const MARGIN: u32 = 16;
const BACKDROP: Rgba<u8> = Rgba([28, 28, 32, 255]);
const BORDER: Rgba<u8> = Rgba([72, 72, 82, 255]);

/// Stitches four frames into one 2×2 overview PNG with neutral gutter and 1 px frame borders.
#[must_use]
pub fn stitch_contact_sheet(frames: &ContactSheetFrames) -> RgbaImage {
    let left_w = frames
        .light_regular
        .width()
        .max(frames.dark_regular.width());
    let right_w = frames
        .light_compact
        .width()
        .max(frames.dark_compact.width());
    let top_h = frames
        .light_regular
        .height()
        .max(frames.light_compact.height());
    let bottom_h = frames
        .dark_regular
        .height()
        .max(frames.dark_compact.height());

    let total_w = MARGIN * 2 + left_w + GUTTER + right_w;
    let total_h = MARGIN * 2 + top_h + GUTTER + bottom_h;
    let mut canvas = RgbaImage::from_pixel(total_w, total_h, BACKDROP);

    let placements = [
        (&frames.light_regular, MARGIN, MARGIN),
        (&frames.light_compact, MARGIN + left_w + GUTTER, MARGIN),
        (&frames.dark_regular, MARGIN, MARGIN + top_h + GUTTER),
        (
            &frames.dark_compact,
            MARGIN + left_w + GUTTER,
            MARGIN + top_h + GUTTER,
        ),
    ];

    for (frame, ox, oy) in placements {
        draw_border(&mut canvas, ox, oy, frame.width(), frame.height());
        imageops::overlay(&mut canvas, frame, i64::from(ox), i64::from(oy));
    }

    canvas
}

fn draw_border(canvas: &mut RgbaImage, ox: u32, oy: u32, width: u32, height: u32) {
    if width == 0 || height == 0 {
        return;
    }
    let x0 = ox.saturating_sub(1);
    let y0 = oy.saturating_sub(1);
    let x1 = (ox + width).min(canvas.width().saturating_sub(1));
    let y1 = (oy + height).min(canvas.height().saturating_sub(1));
    for x in x0..=x1 {
        canvas.put_pixel(x, y0, BORDER);
        canvas.put_pixel(x, y1, BORDER);
    }
    for y in y0..=y1 {
        canvas.put_pixel(x0, y, BORDER);
        canvas.put_pixel(x1, y, BORDER);
    }
}

/// Composites an offscreen native sheet capture centered over its dimmed parent window so
/// offscreen screenshots preserve both the parent context and floating macOS sheets.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::suboptimal_flops,
    reason = "pixel-level SDF and Porter-Duff compositing over bounded screenshot dimensions"
)]
pub(crate) fn composite_sheet_over_parent(parent: &mut RgbaImage, sheet: &RgbaImage, scale: f32) {
    let (pw, ph) = (parent.width() as i32, parent.height() as i32);
    let (sw, sh) = (sheet.width() as i32, sheet.height() as i32);
    if pw == 0 || ph == 0 || sw == 0 || sh == 0 {
        return;
    }

    for pixel in parent.pixels_mut() {
        pixel[0] = (f32::from(pixel[0]) * 0.75).round() as u8;
        pixel[1] = (f32::from(pixel[1]) * 0.75).round() as u8;
        pixel[2] = (f32::from(pixel[2]) * 0.75).round() as u8;
    }

    let ox = (pw - sw) / 2;
    let oy = (ph - sh) / 2;
    let half_w = sw as f32 * 0.5;
    let half_h = sh as f32 * 0.5;
    let radius = (20.0 * scale.max(1.0)).min(half_w).min(half_h);
    let cx = ox as f32 + half_w;
    let cy = oy as f32 + half_h;

    let rounded_rect_sdf = |px: f32, py: f32, center_x: f32, center_y: f32| -> f32 {
        let qx = (px - center_x).abs() - (half_w - radius);
        let qy = (py - center_y).abs() - (half_h - radius);
        qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
    };

    let shadow_offset_y = 14.0 * scale.max(1.0);
    let shadow_blur = 28.0 * scale.max(1.0);
    let shadow_pad = (shadow_blur * 1.5).ceil() as i32;
    let sx0 = (ox - shadow_pad).max(0);
    let sy0 = (oy - shadow_pad).max(0);
    let sx1 = (ox + sw + shadow_pad).min(pw);
    let sy1 = (oy + sh + shadow_pad + shadow_offset_y.ceil() as i32).min(ph);
    for y in sy0..sy1 {
        for x in sx0..sx1 {
            let sdf = rounded_rect_sdf(x as f32 + 0.5, y as f32 + 0.5, cx, cy + shadow_offset_y);
            if sdf < shadow_blur * 1.5 {
                let d = sdf.max(0.0);
                let t = (1.0 - d / (shadow_blur * 1.5)).clamp(0.0, 1.0);
                let alpha = 0.42 * t * t;
                let out = parent.get_pixel_mut(x as u32, y as u32);
                let inv = 1.0 - alpha;
                out[0] = (f32::from(out[0]) * inv).round() as u8;
                out[1] = (f32::from(out[1]) * inv).round() as u8;
                out[2] = (f32::from(out[2]) * inv).round() as u8;
            }
        }
    }

    for sy in 0..sh {
        let dy = oy + sy;
        if dy < 0 || dy >= ph {
            continue;
        }
        for sx in 0..sw {
            let dx = ox + sx;
            if dx < 0 || dx >= pw {
                continue;
            }
            let sdf = rounded_rect_sdf(dx as f32 + 0.5, dy as f32 + 0.5, cx, cy);
            let coverage = (0.5 - sdf).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let src = sheet.get_pixel(sx as u32, sy as u32);
            let alpha = (f32::from(src[3]) / 255.0) * coverage;
            let inv = 1.0 - alpha;
            let dst = parent.get_pixel_mut(dx as u32, dy as u32);
            dst[0] = (f32::from(src[0]) * alpha + f32::from(dst[0]) * inv).round() as u8;
            dst[1] = (f32::from(src[1]) * alpha + f32::from(dst[1]) * inv).round() as u8;
            dst[2] = (f32::from(src[2]) * alpha + f32::from(dst[2]) * inv).round() as u8;
            dst[3] = 255;
        }
    }
}
