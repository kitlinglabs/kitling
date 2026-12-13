//! Offscreen PNG encoding and 2×2 contact-sheet stitching.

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
