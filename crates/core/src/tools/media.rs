//! One preparation pipeline for images that are about to enter the
//! conversation: tool previews and the user's own uploads. Each image passes
//! through it once, before it is saved; images already in history or already
//! prepared (JPEG) are never touched, so the cached prefix stays byte-identical.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, codecs::jpeg::JpegEncoder, imageops::FilterType};
use serde_json::Value;
use std::io::Cursor;

/// The API takes images up to 5 MB in base64: one limit for uploads and previews.
pub const MAX_IMAGE_BYTES: u64 = 3_932_160;
// Soft transport budget for one message's images. Never drop a page just
// because it compresses poorly. Small images and images with transparency stay
// intact.
const TARGET_BYTES: usize = 2 * 1024 * 1024;
const MAX_EDGE: u32 = 2048;

/// Base64 bytes one image may take: the shared budget rule for both sides.
fn threshold(count: usize) -> usize {
    (TARGET_BYTES / count.max(1)).clamp(128 * 1024, 384 * 1024)
}

fn candidates(blocks: &mut [Value]) -> impl Iterator<Item = &mut Value> {
    let limit = threshold(blocks.iter().filter(|b| b["type"] == "image").count());
    blocks.iter_mut().filter(move |b| {
        b["type"] == "image"
            && b["source"]["type"] == "base64"
            && b["source"]["media_type"] == "image/png"
            && b["source"]["data"]
                .as_str()
                .is_some_and(|s| s.len() >= limit)
    })
}

fn set_jpeg(block: &mut Value, data: String) {
    block["source"]["media_type"] = Value::String("image/jpeg".into());
    block["source"]["data"] = Value::String(data);
}

pub(crate) async fn prepare(blocks: &mut [Value], resize: bool) {
    for block in candidates(blocks) {
        let encoded = block["source"]["data"].as_str().unwrap().to_owned();
        if let Ok(Some(data)) = tokio::task::spawn_blocking(move || preview(&encoded, resize)).await
        {
            set_jpeg(block, data);
        }
    }
}

// Error recovery drains the queue and saves its receipts in one synchronous
// operation. Keep the same encoding rules without yielding between them.
pub(crate) fn prepare_pending(blocks: &mut [Value]) {
    for block in candidates(blocks) {
        if let Some(data) = preview(block["source"]["data"].as_str().unwrap(), true) {
            set_jpeg(block, data);
        }
    }
}

pub(super) async fn oversized_preview(path: std::path::PathBuf, resize: bool) -> Option<Value> {
    use std::io::Read;
    tokio::task::spawn_blocking(move ||{
        const MAX_SOURCE:u64=16*1024*1024;
        let mut raw=Vec::new();
        std::fs::File::open(path).ok()?.take(MAX_SOURCE+1).read_to_end(&mut raw).ok()?;
        if raw.len() as u64>MAX_SOURCE {return None;}
        let jpeg=encode(&raw,resize)?;
        if jpeg.len() as u64>MAX_IMAGE_BYTES {return None;}
        Some(serde_json::json!({"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":STANDARD.encode(jpeg)}}))
    }).await.ok().flatten()
}
fn preview(encoded: &str, resize: bool) -> Option<String> {
    Some(STANDARD.encode(encode(&STANDARD.decode(encoded).ok()?, resize)?))
}
fn encode(raw: &[u8], resize: bool) -> Option<Vec<u8>> {
    let mut reader = ImageReader::with_format(Cursor::new(raw), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?;
    if image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p[3] != 255) {
        return None;
    }
    if resize && image.width().max(image.height()) > MAX_EDGE {
        image = image.resize(MAX_EDGE, MAX_EDGE, FilterType::Lanczos3);
    }
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 90)
        .encode_image(&image.to_rgb8())
        .ok()?;
    // Avoid introducing loss for marginal savings.
    (bytes.len() * 5 < raw.len() * 4).then_some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_preview_keeps_transparency_and_small_inputs() {
        assert!(preview("bad", true).is_none());
        let mut img = image::RgbaImage::new(2300, 180);
        for (i, p) in img.pixels_mut().enumerate() {
            let v = (i as u32).wrapping_mul(2654435761);
            *p = image::Rgba([(v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, 255]);
        }
        let png = |img: &image::RgbaImage| {
            let mut out = Cursor::new(Vec::new());
            img.write_to(&mut out, ImageFormat::Png).unwrap();
            STANDARD.encode(out.into_inner())
        };
        let encoded = png(&img);
        let out = preview(&encoded, true).unwrap();
        assert!(out.len() < encoded.len());
        assert_eq!(
            image::load_from_memory(&STANDARD.decode(out).unwrap())
                .unwrap()
                .width(),
            MAX_EDGE
        );
        img.get_pixel_mut(0, 0)[3] = 0;
        assert!(preview(&png(&img), true).is_none());
    }
}
