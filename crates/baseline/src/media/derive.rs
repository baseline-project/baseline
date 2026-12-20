//! Image derivatives: every named size and crop, in AVIF, WebP and the original's own format,
//! made by the `media.derive` job on the background queue. Nothing here runs in a request.
//!
//! - **Sizes** (`media_image_size`; thumb 320, medium 960, large 1920 by default): the whole
//!   image scaled to that width, never wider than the original.
//! - **Crops** (`media_crop_style`; card 4:3, banner 3:1, square 1:1, social 1.9:1): the
//!   largest rectangle of that shape around the focal point, or the editor's own rectangle,
//!   scaled to the style's size (never up).
//! - **Formats**: AVIF (lossy, `ravif` via the `image` crate: pure Rust, rav1e without
//!   assembly), WebP (lossless: the `image` crate's pure-Rust encoder only does lossless) and the
//!   original's own format (JPEG at quality 82, PNG, or WebP). AVIF and WebP are kept only when
//!   smaller than the original-format file at the same size, so a `<picture>` never sends a
//!   bigger file to a browser that understands more.
//! - **Inputs**: JPEG, PNG and WebP. GIF (it may be animated) and AVIF (no pure-Rust decoder)
//!   are served as uploaded.
//!
//! A derivative's key hashes the source's SHA-256, the size or crop and the format, so its URL
//! is immutable, and a new focal point or file gives new URLs. The job is idempotent: running
//! it twice writes the same keys.

use super::{Media, store};
#[cfg(feature = "manage")]
use crate::jobs;
use anyhow::Context;
use image::{DynamicImage, ImageDecoder, ImageReader, imageops::FilterType};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgExecutor, PgPool};
use std::collections::HashMap;
use std::io::Cursor;
use uuid::Uuid;

/// The job kind.
pub const JOB: &str = "media.derive";
/// Bump when the output of the same input changes (encoder settings), to make new keys.
pub const VERSION: u32 = 1;
const JPEG_QUALITY: u8 = 82;
const AVIF_QUALITY: u8 = 62;
/// rav1e speed 1 (slow, small) to 10 (fast). 8 keeps a 1920px image to about a second.
const AVIF_SPEED: u8 = 8;

/// One file made from an original.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Derivative {
    /// The size or crop style's name.
    pub name: String,
    #[serde(default)]
    pub crop: bool,
    /// `avif`, `webp`, `jpg`, `png`.
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub key: String,
    pub bytes: u64,
    /// The original's SHA-256 it was made from.
    pub sha: String,
}

impl Derivative {
    pub fn url(&self) -> String {
        super::keys::url(&self.key)
    }
    pub fn mime(&self) -> &'static str {
        mime_of(&self.format)
    }
}

pub fn mime_of(format: &str) -> &'static str {
    match format {
        "avif" => "image/avif",
        "webp" => "image/webp",
        "png" => "image/png",
        "gif" => "image/gif",
        _ => "image/jpeg",
    }
}

/// A named image size.
#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct Size {
    pub name: String,
    pub width: i32,
}

/// A named crop.
#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct CropStyle {
    pub name: String,
    pub label: String,
    pub width: i32,
    pub height: i32,
    pub ratio_label: String,
}

pub async fn sizes<'e>(db: impl PgExecutor<'e>) -> sqlx::Result<Vec<Size>> {
    sqlx::query_as("SELECT name, width FROM media_image_size ORDER BY width, name")
        .fetch_all(db)
        .await
}

pub async fn crop_styles<'e>(db: impl PgExecutor<'e>) -> sqlx::Result<Vec<CropStyle>> {
    sqlx::query_as(
        "SELECT name, label, width, height, ratio_label FROM media_crop_style ORDER BY position, name",
    )
    .fetch_all(db)
    .await
}

/// The derivatives of `m`'s current file that are ready.
pub fn ready(m: &Media) -> Vec<Derivative> {
    serde_json::from_value::<Vec<Derivative>>(m.derivatives.clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|d| d.sha == m.sha256)
        .collect()
}

/// Whether derivatives can be made from this original.
pub fn can_derive(ext: &str) -> bool {
    matches!(ext, "jpg" | "png" | "webp")
}

#[cfg(feature = "manage")]
/// Queue (re)making `id`'s derivatives.
pub async fn queue<'e>(db: impl PgExecutor<'e>, id: Uuid) -> sqlx::Result<()> {
    jobs::enqueue(
        db,
        jobs::Job::new(JOB, json!({ "id": id })).dedupe(format!("{JOB}:{id}")),
    )
    .await?;
    Ok(())
}

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// The largest `rw:rh` rectangle in a `w`×`h` image that keeps the focal point (fractions) as
/// near its middle as the edges allow.
pub fn focal_crop(w: u32, h: u32, fx: f32, fy: f32, rw: u32, rh: u32) -> Rect {
    let (w64, h64) = (f64::from(w), f64::from(h));
    let ratio = f64::from(rw) / f64::from(rh.max(1));
    let place = |len: f64, total: f64, at: f32| -> u32 {
        let start = (f64::from(at.clamp(0.0, 1.0)) * total - len / 2.0).clamp(0.0, total - len);
        start.round() as u32
    };
    if w64 / h64 > ratio {
        let cw = (h64 * ratio).round().clamp(1.0, w64);
        Rect {
            x: place(cw, w64, fx),
            y: 0,
            w: cw as u32,
            h,
        }
    } else {
        let ch = (w64 / ratio).round().clamp(1.0, h64);
        Rect {
            x: 0,
            y: place(ch, h64, fy),
            w,
            h: ch as u32,
        }
    }
}

/// An editor's rectangle (fractions `{"x","y","w","h"}`), made the style's shape around its
/// middle and kept inside the image.
pub fn explicit_crop(v: &Value, w: u32, h: u32, rw: u32, rh: u32) -> Option<Rect> {
    let f = |k: &str| v.get(k).and_then(Value::as_f64).map(|x| x.clamp(0.0, 1.0));
    let (x, y, cw, ch) = (f("x")?, f("y")?, f("w")?, f("h")?);
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }
    let (w64, h64) = (f64::from(w), f64::from(h));
    let (px, py) = (x * w64, y * h64);
    let (pw, ph) = ((cw * w64).min(w64 - px), (ch * h64).min(h64 - py));
    if pw < 1.0 || ph < 1.0 {
        return None;
    }
    let ratio = f64::from(rw) / f64::from(rh.max(1));
    let (fw, fh) = if pw / ph > ratio {
        (ph * ratio, ph)
    } else {
        (pw, pw / ratio)
    };
    Some(Rect {
        x: (px + (pw - fw) / 2.0).round() as u32,
        y: (py + (ph - fh) / 2.0).round() as u32,
        w: (fw.round() as u32).max(1),
        h: (fh.round() as u32).max(1),
    })
}

/// One output shape: a source rectangle and the size to scale it to.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub names: Vec<String>,
    pub crop: bool,
    pub src: Rect,
    pub out_w: u32,
    pub out_h: u32,
}

impl Spec {
    fn describe(&self) -> String {
        let r = self.src;
        format!(
            "{},{},{},{}>{}x{}",
            r.x, r.y, r.w, r.h, self.out_w, self.out_h
        )
    }
}

/// What to make for an `w`×`h` image (already turned upright).
pub fn plan(m: &Media, w: u32, h: u32, sizes: &[Size], crops: &[CropStyle]) -> Vec<Spec> {
    let mut out: Vec<Spec> = Vec::new();
    let whole = Rect { x: 0, y: 0, w, h };
    for s in sizes {
        let tw = (s.width.max(1) as u32).min(w);
        let th = ((f64::from(h) * f64::from(tw) / f64::from(w)).round() as u32).max(1);
        match out.iter_mut().find(|x| !x.crop && x.out_w == tw) {
            Some(x) => x.names.push(s.name.clone()),
            None => out.push(Spec {
                names: vec![s.name.clone()],
                crop: false,
                src: whole,
                out_w: tw,
                out_h: th,
            }),
        }
    }
    for c in crops {
        let (rw, rh) = (c.width.max(1) as u32, c.height.max(1) as u32);
        let rect = m
            .crops
            .get(&c.name)
            .and_then(|v| explicit_crop(v, w, h, rw, rh))
            .unwrap_or_else(|| focal_crop(w, h, m.focal_x, m.focal_y, rw, rh));
        let (ow, oh) = if rect.w >= rw {
            (rw, rh)
        } else {
            (
                rect.w,
                ((f64::from(rect.w) * f64::from(rh) / f64::from(rw)).round() as u32).max(1),
            )
        };
        out.push(Spec {
            names: vec![c.name.clone()],
            crop: true,
            src: rect,
            out_w: ow,
            out_h: oh,
        });
    }
    out
}

fn key_for(sha: &str, spec: &Spec, format: &str) -> String {
    let h = Sha256::digest(format!("v{VERSION}|{sha}|{}|{format}", spec.describe()).as_bytes());
    super::keys::derivative(&store::hex(&h)[..32], format)
}

/// The most pixels an image may have. A small file can claim any size: a 2 MB PNG of
/// 20,000 × 20,000 pixels decodes to 1.6 GB. Fifty megapixels covers phone and camera
/// photos, and is 200 MB decoded.
pub const MAX_PIXELS: u64 = 50_000_000;

/// Whether an image of this size is small enough to decode ([`MAX_PIXELS`]).
pub fn fits(width: u32, height: u32) -> bool {
    u64::from(width) * u64::from(height) <= MAX_PIXELS
}

/// Decode, turned upright by its EXIF orientation. Refuses an image over [`MAX_PIXELS`]
/// before any pixel is decoded.
pub fn decode(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut dec = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()?
        .into_decoder()?;
    let (w, h) = dec.dimensions();
    anyhow::ensure!(
        fits(w, h),
        "the image is {w} × {h} pixels, over the limit of {} megapixels",
        MAX_PIXELS / 1_000_000
    );
    let orientation = dec.orientation()?;
    let mut img = DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// Width and height as shown (EXIF rotation applied), from the header only.
pub fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut dec = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = dec.dimensions();
    let o = dec.orientation().ok()?;
    use image::metadata::Orientation::*;
    Some(match o {
        Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH => (h, w),
        _ => (w, h),
    })
}

fn encode(img: &DynamicImage, format: &str) -> anyhow::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let alpha = img.color().has_alpha();
    match format {
        "avif" => {
            let enc = image::codecs::avif::AvifEncoder::new_with_speed_quality(
                &mut buf,
                AVIF_SPEED,
                AVIF_QUALITY,
            );
            if alpha {
                DynamicImage::ImageRgba8(img.to_rgba8()).write_with_encoder(enc)?;
            } else {
                DynamicImage::ImageRgb8(img.to_rgb8()).write_with_encoder(enc)?;
            }
        }
        "webp" => {
            let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut buf);
            if alpha {
                DynamicImage::ImageRgba8(img.to_rgba8()).write_with_encoder(enc)?;
            } else {
                DynamicImage::ImageRgb8(img.to_rgb8()).write_with_encoder(enc)?;
            }
        }
        "png" => {
            let enc = image::codecs::png::PngEncoder::new(&mut buf);
            img.write_with_encoder(enc)?;
        }
        _ => {
            let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, JPEG_QUALITY);
            DynamicImage::ImageRgb8(img.to_rgb8()).write_with_encoder(enc)?;
        }
    }
    Ok(buf)
}

/// One encoded file, before it is stored.
pub struct Made {
    pub derivative: Derivative,
    pub data: Vec<u8>,
}

/// Every derivative of `bytes` (CPU-bound: call from a blocking thread).
pub fn make_all(
    m: &Media,
    bytes: &[u8],
    sizes: &[Size],
    crops: &[CropStyle],
) -> anyhow::Result<Vec<Made>> {
    let img = decode(bytes).context("decode the original")?;
    let (w, h) = (img.width(), img.height());
    let fallback = match m.ext.as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    };
    let mut out = Vec::new();
    for spec in plan(m, w, h, sizes, crops) {
        let r = spec.src;
        let part = if r == (Rect { x: 0, y: 0, w, h }) {
            img.clone()
        } else {
            img.crop_imm(r.x, r.y, r.w, r.h)
        };
        let sized = if part.width() == spec.out_w && part.height() == spec.out_h {
            part
        } else {
            part.resize_exact(spec.out_w, spec.out_h, FilterType::CatmullRom)
        };
        let mut formats = vec![fallback];
        for f in ["avif", "webp"] {
            if !formats.contains(&f) {
                formats.push(f);
            }
        }
        let mut fallback_bytes = usize::MAX;
        for format in formats {
            let data = encode(&sized, format).with_context(|| format!("encode {format}"))?;
            if format == fallback {
                fallback_bytes = data.len();
            } else if data.len() >= fallback_bytes {
                continue; // no smaller than the original's format: not worth a <source>
            }
            let key = key_for(&m.sha256, &spec, format);
            for name in &spec.names {
                out.push(Made {
                    derivative: Derivative {
                        name: name.clone(),
                        crop: spec.crop,
                        format: format.to_string(),
                        width: spec.out_w,
                        height: spec.out_h,
                        key: key.clone(),
                        bytes: data.len() as u64,
                        sha: m.sha256.clone(),
                    },
                    data: if name == &spec.names[0] {
                        data.clone()
                    } else {
                        Vec::new() // same key: stored once
                    },
                });
            }
        }
    }
    Ok(out)
}

#[cfg(feature = "manage")]
/// The job: make and store `payload.id`'s derivatives, then record them if the file is
/// still the one they were made from.
pub async fn run(db: &PgPool, payload: &Value) -> anyhow::Result<()> {
    let id: Uuid = payload
        .get("id")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
        .context("payload needs an id")?;
    // In the job's site scope (`jobs`): another site's file is a missing one.
    let sql = format!(
        "SELECT {} FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        super::COLUMNS
    );
    let Some(m): Option<Media> = sqlx::query_as(&sql)
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(db)
        .await?
    else {
        return Ok(()); // deleted since: nothing to do
    };
    if !m.is_image() || !can_derive(&m.ext) {
        return Ok(());
    }
    let bytes = super::store()
        .get(&m.key())
        .await?
        .with_context(|| format!("original {} is missing from the store", m.key()))?;
    let (sizes, crops) = (sizes(db).await?, crop_styles(db).await?);
    let m2 = m.clone();
    let made = tokio::task::spawn_blocking(move || make_all(&m2, &bytes, &sizes, &crops)).await?;
    let made = match made {
        Ok(x) => x,
        Err(e) => {
            sqlx::query("UPDATE media SET derive_error = $2 WHERE id = $1")
                .bind(id)
                .bind(format!("{e:#}"))
                .execute(db)
                .await?;
            return Err(e);
        }
    };
    let mut list = Vec::with_capacity(made.len());
    let mut stored: HashMap<String, ()> = HashMap::new();
    for x in made {
        if !x.data.is_empty() && stored.insert(x.derivative.key.clone(), ()).is_none() {
            super::store()
                .put(
                    &x.derivative.key,
                    x.data.into(),
                    mime_of(&x.derivative.format),
                )
                .await
                .with_context(|| format!("store {}", x.derivative.key))?;
        }
        list.push(x.derivative);
    }
    sqlx::query(
        "UPDATE media SET derivatives = $2, derive_error = '' WHERE id = $1 AND sha256 = $3",
    )
    .bind(id)
    .bind(serde_json::to_value(&list)?)
    .bind(&m.sha256)
    .execute(db)
    .await?;
    // Pages drawn while the derivatives were on their way show the original.
    crate::theme::media_changed(db, id).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small file that claims a huge picture (a decompression bomb) is refused from its
    /// header, at upload and again before decoding.
    #[tokio::test]
    async fn an_image_with_too_many_pixels_is_refused() {
        assert!(fits(8000, 6000));
        assert!(!fits(20_000, 20_000));
        assert!(!fits(u32::MAX, u32::MAX));
        // 9000 × 6000 of one grey: 54 megapixels in a few kilobytes of PNG.
        let mut png = Vec::new();
        image::GrayImage::new(9000, 6000)
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        assert!(png.len() < 1 << 20, "{} bytes", png.len());
        let e = decode(&png).unwrap_err().to_string();
        assert!(e.contains("9000 × 6000"), "{e}");
        let e = crate::media::service::check_file(&png.into())
            .await
            .err()
            .expect("refused at upload");
        assert_eq!(e.errors[0].code, "too_many_pixels");
    }

    #[test]
    fn focal_crops_stay_inside_and_follow_the_point() {
        // 2400×1600, 3:1 banner: full width, 800 tall, centred on y = 0.38 → 608 - 400.
        let r = focal_crop(2400, 1600, 0.62, 0.38, 3, 1);
        assert_eq!(
            r,
            Rect {
                x: 0,
                y: 208,
                w: 2400,
                h: 800
            }
        );
        // Square: 1600 wide, centred on x = 0.62 → 1488 - 800 = 688.
        let r = focal_crop(2400, 1600, 0.62, 0.38, 1, 1);
        assert_eq!(
            r,
            Rect {
                x: 688,
                y: 0,
                w: 1600,
                h: 1600
            }
        );
        // A point at the edge pins the crop to that edge.
        let r = focal_crop(2400, 1600, 1.0, 0.0, 1, 1);
        assert_eq!(r.x + r.w, 2400);
        let r = focal_crop(2400, 1600, 0.5, 1.0, 3, 1);
        assert_eq!(r.y + r.h, 1600);
    }

    #[test]
    fn explicit_crops_take_the_style_shape() {
        let v = json!({"x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0});
        let r = explicit_crop(&v, 2000, 1000, 1, 1).unwrap();
        assert_eq!(
            r,
            Rect {
                x: 0,
                y: 0,
                w: 1000,
                h: 1000
            }
        );
        assert!(explicit_crop(&json!({"x": 0.2}), 10, 10, 1, 1).is_none());
    }
}
