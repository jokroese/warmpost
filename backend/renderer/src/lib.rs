use std::{io::Cursor, sync::LazyLock};

use ab_glyph::{Font, FontRef, ScaleFont, point};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, GrayImage, ImageDecoder, ImageFormat, ImageReader, Limits, Luma,
    imageops::{self, FilterType},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

pub const VERSION: u8 = 1;
pub const WIDTH: u32 = 384;
pub const MAX_ROWS: u32 = 1600;
pub const MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
const MAX_PIXELS: u64 = 8_000_000;
const TEXT_WIDTH: u32 = 344;
const TEXT_SIZE: f32 = 22.;
const FONT_BYTES: &[u8] = include_bytes!("../fonts/AtkinsonHyperlegible-Regular.ttf");
static FONT: LazyLock<FontRef<'static>> =
    LazyLock::new(|| FontRef::try_from_slice(FONT_BYTES).expect("bundled font must load"));

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Post {
    pub text: String,
    pub name: String,
    pub image: Option<String>,
}

pub struct Raster {
    pub height: u32,
    pub bytes: Vec<u8>,
    pub sha256: String,
}

impl Raster {
    pub fn from_packed(height: u32, bytes: Vec<u8>) -> Result<Self, &'static str> {
        if height == 0 || height > MAX_ROWS || bytes.len() != (WIDTH / 8 * height) as usize {
            return Err("The preview raster is invalid.");
        }
        let sha256 = hex::encode(Sha256::digest(&bytes));
        Ok(Self { height, bytes, sha256 })
    }

    pub fn preview(&self) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            self.height > 0
                && self.height <= MAX_ROWS
                && self.bytes.len() == (WIDTH / 8 * self.height) as usize,
            "invalid stored raster dimensions"
        );

        let pixels = self.bytes.iter().flat_map(|byte| {
            (0..8)
                .rev()
                .map(move |shift| if byte & (1 << shift) == 0 { 255 } else { 0 })
        });
        let mut png = Cursor::new(Vec::new());
        GrayImage::from_raw(WIDTH, self.height, pixels.collect())
            .expect("dimensions checked above")
            .write_to(&mut png, ImageFormat::Png)?;
        Ok(png.into_inner())
    }
}

pub fn render(post: Post) -> Result<Raster, &'static str> {
    if post.name.chars().count() > 60 {
        return Err("Keep the signature to 60 characters.");
    }
    if post.text.chars().count() > 8_000 {
        return Err("This post is too long for one strip. Please shorten your note.");
    }
    let text: String = post
        .text
        .trim()
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ")
        .nfc()
        .collect();
    let name: String = post
        .name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .nfc()
        .collect();
    let image = post.image.as_deref().filter(|s| !s.is_empty());
    if text.is_empty() && image.is_none() {
        return Err("Write a note or add a photo first.");
    }
    let signature = (!name.is_empty()).then(|| format!("— {name}"));
    if text
        .chars()
        .chain(signature.iter().flat_map(|s| s.chars()))
        .any(|c| c != '\n' && FONT.glyph_id(c).0 == 0)
    {
        return Err("This note contains characters the printer font cannot render.");
    }

    let lines = wrap(&text)?;
    let photo = image.map(decode_photo).transpose()?;
    let mut height = 48 + lines.len() as u32 * 29;
    if let Some(photo) = &photo {
        height += photo.height() + 24;
    }
    if signature.is_some() {
        height += 40;
    }
    if height > MAX_ROWS {
        return Err("This post is too long for one strip. Please shorten your note.");
    }

    let mut canvas = GrayImage::from_pixel(WIDTH, height, Luma([255]));
    let mut y = 24;
    for line in lines {
        draw(&mut canvas, &line, y, TEXT_SIZE);
        y += 29;
    }
    if let Some(photo) = &photo {
        imageops::replace(
            &mut canvas,
            photo,
            i64::from((WIDTH - photo.width()) / 2),
            y + 12,
        );
        y += i64::from(photo.height() + 24);
    }
    if let Some(signature) = signature {
        let size = (9..=18)
            .rev()
            .find(|size| width(&signature, *size as f32) <= TEXT_WIDTH as f32)
            .ok_or("This signature is too wide. Please shorten it.")?;
        draw(&mut canvas, &signature, y + 10, size as f32);
    }

    let bytes = dither(&canvas);
    Raster::from_packed(height, bytes)
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::{Post, Raster, render};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    pub struct BrowserRaster(Raster);

    #[wasm_bindgen]
    impl BrowserRaster {
        #[wasm_bindgen(getter)]
        pub fn height(&self) -> u32 { self.0.height }

        pub fn packed(&self) -> Vec<u8> { self.0.bytes.clone() }

        pub fn preview_png(&self) -> Result<Vec<u8>, JsValue> {
            self.0.preview().map_err(|error| JsValue::from_str(&error.to_string()))
        }
    }

    #[wasm_bindgen]
    pub fn render_post(text: String, name: String, image: Option<String>) -> Result<BrowserRaster, JsValue> {
        render(Post { text, name, image })
            .map(BrowserRaster)
            .map_err(JsValue::from_str)
    }
}

/// Shared positioning for wrapping and drawing, including kerning and glyph overhang.
fn layout(text: &str, size: f32, mut visit: impl FnMut(ab_glyph::OutlinedGlyph)) -> f32 {
    // Match the previous renderer's nominal size in pixels per em.
    let scale = FONT
        .pt_to_px_scale(size * 0.75)
        .expect("bundled font has em units");
    let face = FONT.as_scaled(scale);
    let mut pen = 0.;
    let mut right: f32 = 0.;
    let mut previous = None;
    for c in text.chars() {
        let id = face.glyph_id(c);
        if let Some(previous) = previous {
            pen += face.kern(previous, id);
        }
        if let Some(outline) =
            FONT.outline_glyph(id.with_scale_and_position(scale, point(pen, face.ascent())))
        {
            right = right.max(outline.px_bounds().max.x);
            visit(outline);
        }
        pen += face.h_advance(id);
        previous = Some(id);
    }
    right.max(pen)
}

fn width(text: &str, size: f32) -> f32 {
    layout(text, size, |_| {})
}

fn wrap(text: &str) -> Result<Vec<String>, &'static str> {
    let mut lines = Vec::new();
    if text.is_empty() {
        return Ok(lines);
    }
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for ch in paragraph.chars() {
            let prior_len = line.len();
            line.push(ch);
            if width(&line, TEXT_SIZE) > TEXT_WIDTH as f32 {
                let (head, tail) = match line[..prior_len].rfind(' ') {
                    Some(at) if at > 0 => (&line[..at], &line[at + 1..]),
                    _ => line.split_at(prior_len),
                };
                lines.push(head.trim_end().to_owned());
                line = tail.trim_start().to_owned();
            }
        }
        lines.push(line.trim_end().to_owned());
        if lines.len() > (MAX_ROWS / 29) as usize {
            return Err("This post is too long for one strip. Please shorten your note.");
        }
    }
    Ok(lines)
}

fn draw(canvas: &mut GrayImage, text: &str, y: i64, size: f32) {
    layout(text, size, |outline| {
        let bounds = outline.px_bounds();
        let x_start = 20_i64 + bounds.min.x as i64;
        let y_start = y + bounds.min.y as i64;
        outline.draw(|x, y, coverage| {
            let x = x_start + i64::from(x);
            let y = y_start + i64::from(y);
            if (0..i64::from(WIDTH)).contains(&x) && (0..i64::from(canvas.height())).contains(&y) {
                let pixel = canvas.get_pixel_mut(x as u32, y as u32);
                pixel.0[0] = (f32::from(pixel.0[0]) * (1. - coverage)).round() as u8;
            }
        });
    });
}

fn decode_photo(data: &str) -> Result<GrayImage, &'static str> {
    const INVALID: &str = "That photo could not be opened. Choose a JPEG, PNG or WebP photo.";
    let encoded = data.split_once(',').map_or(data, |(_, encoded)| encoded);
    if encoded.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return Err("Choose a photo no larger than 5 MiB.");
    }
    let raw = STANDARD.decode(encoded).map_err(|_| INVALID)?;
    if raw.len() > MAX_IMAGE_BYTES {
        return Err("Choose a photo no larger than 5 MiB.");
    }
    let format = image::guess_format(&raw).map_err(|_| INVALID)?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return Err(INVALID);
    }
    let mut reader = ImageReader::with_format(Cursor::new(raw), format);
    let mut limits = Limits::default();
    limits.max_image_height = Some(MAX_PIXELS as u32);
    limits.max_image_width = Some(MAX_PIXELS as u32);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|_| INVALID)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("Choose a photo with at most 8 million pixels.");
    }
    limits.reserve(decoder.total_bytes()).map_err(|_| INVALID)?;
    decoder.set_limits(limits).map_err(|_| INVALID)?;
    let orientation = decoder.orientation().map_err(|_| INVALID)?;
    let mut photo = DynamicImage::from_decoder(decoder).map_err(|_| INVALID)?;
    photo.apply_orientation(orientation);

    let rgba = photo.into_rgba8();
    let mut grey = GrayImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let [red, green, blue, alpha] = rgba.get_pixel(x, y).0.map(u32::from);
        let lightness = (299 * red + 587 * green + 114 * blue + 500) / 1000;
        Luma([((lightness * alpha + 255 * (255 - alpha) + 127) / 255) as u8])
    });
    drop(rgba);
    if grey.width() > TEXT_WIDTH || grey.height() > 800 {
        let factor =
            (f64::from(TEXT_WIDTH) / f64::from(grey.width())).min(800. / f64::from(grey.height()));
        grey = imageops::resize(
            &grey,
            (f64::from(grey.width()) * factor).round().max(1.) as u32,
            (f64::from(grey.height()) * factor).round().max(1.) as u32,
            FilterType::Lanczos3,
        );
    }
    Ok(grey)
}

fn dither(canvas: &GrayImage) -> Vec<u8> {
    let stride = WIDTH as usize / 8;
    let mut bytes = vec![0; stride * canvas.height() as usize];
    // Padding lets the error falling outside each scanline be discarded.
    let mut current = [0_i32; WIDTH as usize + 2];
    let mut next = current;
    for (row, packed) in canvas.rows().zip(bytes.chunks_exact_mut(stride)) {
        for (x, pixel) in row.enumerate() {
            let value = i32::from(pixel.0[0]) + current[x + 1] / 16;
            let black = value < 128;
            if black {
                packed[x / 8] |= 0x80 >> (x % 8);
            }
            let error = value - if black { 0 } else { 255 };
            current[x + 2] += error * 7;
            next[x] += error * 3;
            next[x + 1] += error * 5;
            next[x + 2] += error;
        }
        current = next;
        next.fill(0);
    }
    bytes
}
