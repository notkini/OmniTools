//! Advanced image operations (M9): compression, crop, watermark, metadata
//! inspection/stripping, favicon generation, and Base64 data-URI conversion.
//!
//! Pure Rust only — no Tauri types, no web-layer filesystem access. Every
//! operation decodes through `processing::imaging` (so the same pixel limits,
//! animation guards, and path validation apply), writes to a private staged
//! directory, and publishes with no-clobber semantics. Unsupported codecs are
//! always an explicit per-file error, never a silently wrong result.
//!
//! Dependency notes (all audited in `NOTICE`):
//! - `png` (MIT/Apache-2.0) replaces `oxipng` for lossless PNG re-encoding;
//!   oxipng's C `libdeflate-sys` build is not portable under MSVC defaults.
//! - `kamadak-exif` (BSD-2-Clause) reads EXIF; metadata stripping is byte-level
//!   so JPEG pixels are never re-compressed just to remove a tag.
//! - `imageproc` + `ab_glyph` draw text; `ico` builds multi-size icons;
//!   `base64` handles data-URI text.

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use crate::processing::imaging::{
    ImageFormat, ImageHooks, ImageJob, ImageOutcome, decode_image, decode_image_with_svg_width,
    encode_and_publish, next_staged_id, run_image_jobs,
};
use ab_glyph::{FontArc, PxScale};
use base64::Engine as _;
use image::{DynamicImage, GenericImageView, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tempfile::NamedTempFile;

// ---------------------------------------------------------------------------
// Wire model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageExOp {
    Compress,
    Crop,
    Watermark,
    MetadataStrip,
    Favicon,
    Base64Encode,
    Base64Decode,
}

/// One batch request. The frontend sends `{ op, quality?, crop?, watermark? }`
/// with only the fields the selected operation needs.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageExRequest {
    pub op: ImageExOp,
    #[serde(default)]
    pub quality: Option<u8>,
    #[serde(default)]
    pub crop: Option<CropSpec>,
    #[serde(default)]
    pub watermark: Option<WatermarkSpec>,
}

impl ImageExRequest {
    pub fn validate(&self) -> Result<(), AppError> {
        if let Some(quality) = self.quality
            && !(1..=100).contains(&quality)
        {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                "quality must be between 1 and 100",
            ));
        }
        match self.op {
            ImageExOp::Crop => self
                .crop
                .as_ref()
                .ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "crop settings are required")
                })?
                .validate(),
            ImageExOp::Watermark => self
                .watermark
                .as_ref()
                .ok_or_else(|| {
                    AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark settings are required",
                    )
                })?
                .validate(),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CropMode {
    Free,
    Aspect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl Anchor {
    /// Fraction of free space kept before / above the placed item.
    fn factors(self) -> (f64, f64) {
        match self {
            Anchor::TopLeft => (0.0, 0.0),
            Anchor::TopCenter => (0.5, 0.0),
            Anchor::TopRight => (1.0, 0.0),
            Anchor::CenterLeft => (0.0, 0.5),
            Anchor::Center => (0.5, 0.5),
            Anchor::CenterRight => (1.0, 0.5),
            Anchor::BottomLeft => (0.0, 1.0),
            Anchor::BottomCenter => (0.5, 1.0),
            Anchor::BottomRight => (1.0, 1.0),
        }
    }
}

fn default_anchor() -> Anchor {
    Anchor::Center
}

fn default_aspect_width() -> f64 {
    1.0
}

fn default_aspect_height() -> f64 {
    1.0
}

fn default_crop_extent() -> f64 {
    100.0
}

fn default_opacity() -> f64 {
    100.0
}

fn default_font_size_percent() -> f64 {
    5.0
}

fn default_margin_percent() -> f64 {
    3.0
}

fn default_image_scale_percent() -> f64 {
    20.0
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CropSpec {
    pub mode: CropMode,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default = "default_crop_extent")]
    pub width: f64,
    #[serde(default = "default_crop_extent")]
    pub height: f64,
    #[serde(default = "default_aspect_width")]
    pub aspect_width: f64,
    #[serde(default = "default_aspect_height")]
    pub aspect_height: f64,
    #[serde(default = "default_anchor")]
    pub anchor: Anchor,
}

impl CropSpec {
    pub fn validate(&self) -> Result<(), AppError> {
        match self.mode {
            CropMode::Free => {
                let values = [self.x, self.y, self.width, self.height];
                if values.iter().any(|value| !value.is_finite()) {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "crop percentages must be finite numbers",
                    ));
                }
                if self.x < 0.0
                    || self.y < 0.0
                    || self.width <= 0.0
                    || self.height <= 0.0
                    || self.x + self.width > 100.0001
                    || self.y + self.height > 100.0001
                {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "crop must stay inside the image: x/y are 0–100 and x+width / y+height cannot exceed 100",
                    ));
                }
            }
            CropMode::Aspect => {
                if !self.aspect_width.is_finite()
                    || !self.aspect_height.is_finite()
                    || self.aspect_width <= 0.0
                    || self.aspect_height <= 0.0
                {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "aspect ratio must be positive",
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkKind {
    Text,
    Image,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatermarkSpec {
    pub kind: WatermarkKind,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default = "default_font_size_percent")]
    pub font_size_percent: f64,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    #[serde(default = "default_anchor")]
    pub position: Anchor,
    #[serde(default = "default_margin_percent")]
    pub margin_percent: f64,
    #[serde(default)]
    pub image_path: Option<String>,
    #[serde(default = "default_image_scale_percent")]
    pub image_scale_percent: f64,
}

impl WatermarkSpec {
    pub fn validate(&self) -> Result<(), AppError> {
        if !self.opacity.is_finite() || !(0.0..=100.0).contains(&self.opacity) {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                "watermark opacity must be between 0 and 100",
            ));
        }
        if !self.margin_percent.is_finite() || !(0.0..=50.0).contains(&self.margin_percent) {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                "watermark margin must be between 0 and 50 percent",
            ));
        }
        match self.kind {
            WatermarkKind::Text => {
                if !(1.0..=50.0).contains(&self.font_size_percent) {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark text size must be between 1 and 50 percent of the image",
                    ));
                }
                let text = self.text.as_deref().unwrap_or("").trim();
                if text.is_empty() {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark text cannot be empty",
                    ));
                }
                if text.chars().count() > 500 || text.contains(['\n', '\r']) {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark text must be a single line of at most 500 characters",
                    ));
                }
                parse_hex_color(self.color.as_deref())?;
            }
            WatermarkKind::Image => {
                if !(1.0..=100.0).contains(&self.image_scale_percent) {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark image scale must be between 1 and 100 percent",
                    ));
                }
                if self
                    .image_path
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
                {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "choose a watermark image first",
                    ));
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Planning + batch
// ---------------------------------------------------------------------------

fn unique_output_name(
    stem: &str,
    suffix: &str,
    extension: &str,
    used: &mut BTreeSet<String>,
) -> String {
    let mut name = format!("{stem}{suffix}.{extension}");
    let mut counter = 1u32;
    while used.contains(&name) {
        name = format!("{stem}{suffix}_{counter}.{extension}");
        counter += 1;
    }
    used.insert(name.clone());
    name
}

/// Plans one job per input, preserving order. Planning-time rejections become
/// per-file errors; they never abort the rest of the batch.
pub fn plan_jobs(
    paths: &[PathBuf],
    output_dir: &Path,
    request: &ImageExRequest,
) -> Vec<Result<ImageJob, AppError>> {
    let mut used = BTreeSet::new();
    paths
        .iter()
        .map(|path| {
            let stem = path
                .file_stem()
                .and_then(|value| value.to_str())
                .filter(|value| !value.is_empty())
                .unwrap_or("image");
            let (suffix, extension) = match request.op {
                ImageExOp::Compress => {
                    let format = input_format(path).ok_or_else(|| {
                        AppError::new(
                            AppErrorCode::InvalidInput,
                            format!(
                                "unsupported input format for compression: {}",
                                path.display()
                            ),
                        )
                    })?;
                    if !matches!(
                        format,
                        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
                    ) {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            "compression supports PNG, JPEG and WebP images",
                        ));
                    }
                    ("-compressed", format.extension())
                }
                ImageExOp::Crop => ("-cropped", preserved_output_format(path).extension()),
                ImageExOp::Watermark => ("-watermarked", preserved_output_format(path).extension()),
                ImageExOp::MetadataStrip => {
                    let format = input_format(path).ok_or_else(|| {
                        AppError::new(
                            AppErrorCode::InvalidInput,
                            format!(
                                "unsupported input format for metadata stripping: {}",
                                path.display()
                            ),
                        )
                    })?;
                    if !matches!(
                        format,
                        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
                    ) {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            "metadata stripping supports JPEG, PNG and WebP images",
                        ));
                    }
                    ("-stripped", format.extension())
                }
                ImageExOp::Favicon => ("-favicon", "ico"),
                ImageExOp::Base64Encode => ("", "base64.txt"),
                ImageExOp::Base64Decode => {
                    let extension = decoded_extension(path)?;
                    ("-decoded", extension)
                }
            };
            let name = unique_output_name(stem, suffix, extension, &mut used);
            Ok(ImageJob {
                path: path.clone(),
                output_path: output_dir.join(name),
            })
        })
        .collect()
}

/// Runs every planned operation through the shared bounded worker pool.
pub fn batch(
    paths: &[PathBuf],
    output_dir: &Path,
    request: &ImageExRequest,
    concurrency_limit: usize,
    cancel: Arc<AtomicBool>,
    hooks: Arc<ImageHooks>,
) -> Vec<ImageOutcome> {
    if let Err(error) = request.validate() {
        return paths
            .iter()
            .map(|path| ImageOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect();
    }

    let planned = plan_jobs(paths, output_dir, request);
    let mut outcomes: Vec<Option<ImageOutcome>> = vec![None; paths.len()];
    let mut jobs = Vec::new();
    let mut job_indices = Vec::new();
    for (index, plan) in planned.into_iter().enumerate() {
        match plan {
            Ok(job) => {
                jobs.push(job);
                job_indices.push(index);
            }
            Err(error) => {
                outcomes[index] = Some(ImageOutcome::Failed {
                    path: paths[index].clone(),
                    error,
                });
            }
        }
    }

    let request = request.clone();
    let batch_outcomes = run_image_jobs(
        jobs,
        move |input, output, cancel| process_one(input, output, &request, cancel),
        concurrency_limit,
        cancel,
        hooks,
    );

    for (outcome, index) in batch_outcomes.into_iter().zip(job_indices) {
        outcomes[index] = Some(outcome);
    }

    outcomes
        .into_iter()
        .enumerate()
        .map(|(index, outcome)| {
            outcome.unwrap_or_else(|| ImageOutcome::Failed {
                path: paths[index].clone(),
                error: AppError::new(
                    AppErrorCode::Io,
                    "internal error: the batch produced no outcome for this file",
                ),
            })
        })
        .collect()
}

#[derive(Debug)]
struct Processed {
    format: ImageFormat,
    width: u32,
    height: u32,
    output_size_bytes: u64,
}

fn process_one(
    input: &Path,
    output: &Path,
    request: &ImageExRequest,
    cancel: &AtomicBool,
) -> ImageOutcome {
    if let Err(error) = validate_read_path(input) {
        return ImageOutcome::Failed {
            path: input.to_path_buf(),
            error,
        };
    }
    let input_size = File::open(input)
        .map(|file| file.metadata().map(|meta| meta.len()))
        .and_then(|result| result)
        .unwrap_or(0);
    if cancel.load(Ordering::Relaxed) {
        return ImageOutcome::Canceled {
            path: input.to_path_buf(),
        };
    }

    let quality = request.quality.unwrap_or(85);
    let result = match request.op {
        ImageExOp::Compress => compress(input, output, quality, cancel),
        ImageExOp::Crop => {
            let Some(spec) = request.crop.as_ref() else {
                return ImageOutcome::Failed {
                    path: input.to_path_buf(),
                    error: AppError::new(AppErrorCode::InvalidInput, "crop settings are required"),
                };
            };
            crop(input, output, spec, quality, cancel)
        }
        ImageExOp::Watermark => {
            let Some(spec) = request.watermark.as_ref() else {
                return ImageOutcome::Failed {
                    path: input.to_path_buf(),
                    error: AppError::new(
                        AppErrorCode::InvalidInput,
                        "watermark settings are required",
                    ),
                };
            };
            watermark(input, output, spec, quality, cancel)
        }
        ImageExOp::MetadataStrip => strip_metadata_file(input, output, cancel),
        ImageExOp::Favicon => favicon(input, output, cancel),
        ImageExOp::Base64Encode => base64_encode_file(input, output, cancel),
        ImageExOp::Base64Decode => base64_decode_file(input, output, cancel),
    };

    match result {
        Ok(processed) => ImageOutcome::Completed {
            path: input.to_path_buf(),
            output_path: output.to_path_buf(),
            staged_file_id: next_staged_id(),
            input_size_bytes: input_size,
            output_size_bytes: processed.output_size_bytes,
            format: processed.format,
            width: processed.width,
            height: processed.height,
        },
        Err(error) if error.code == AppErrorCode::Canceled => ImageOutcome::Canceled {
            path: input.to_path_buf(),
        },
        Err(error) => ImageOutcome::Failed {
            path: input.to_path_buf(),
            error,
        },
    }
}

// ---------------------------------------------------------------------------
// Format helpers
// ---------------------------------------------------------------------------

pub fn format_from_extension(path: &Path) -> Option<ImageFormat> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())?
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::WebP),
        "gif" => Some(ImageFormat::Gif),
        "tif" | "tiff" => Some(ImageFormat::Tiff),
        "ico" => Some(ImageFormat::Ico),
        "bmp" => Some(ImageFormat::Bmp),
        "avif" => Some(ImageFormat::Avif),
        "svg" | "svgz" => Some(ImageFormat::Svg),
        _ => None,
    }
}

fn sniff_format(path: &Path) -> Option<ImageFormat> {
    let mut header = [0u8; 16];
    let mut file = File::open(path).ok()?;
    let read = file.read(&mut header).ok()?;
    let bytes = &header[..read];
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF8") {
        return Some(ImageFormat::Gif);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some(ImageFormat::Tiff);
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::WebP);
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(ImageFormat::Ico);
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && (bytes[8..12] == *b"avif" || bytes[8..12] == *b"avis")
    {
        return Some(ImageFormat::Avif);
    }
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("<svg") || trimmed.starts_with("<?xml") {
        return Some(ImageFormat::Svg);
    }
    None
}

fn input_format(path: &Path) -> Option<ImageFormat> {
    format_from_extension(path).or_else(|| sniff_format(path))
}

/// Crop / watermark keep PNG, JPEG and WebP; everything else is rasterized
/// to PNG so no unsupported encoder is ever guessed.
fn preserved_output_format(path: &Path) -> ImageFormat {
    match input_format(path) {
        Some(ImageFormat::Png) => ImageFormat::Png,
        Some(ImageFormat::Jpeg) => ImageFormat::Jpeg,
        Some(ImageFormat::WebP) => ImageFormat::WebP,
        _ => ImageFormat::Png,
    }
}

fn format_name(path: &Path) -> String {
    if let Some(format) = input_format(path) {
        return format.wire_name().to_string();
    }
    match path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "heic" => "heic".to_string(),
        "heif" => "heif".to_string(),
        other if !other.is_empty() => other.to_string(),
        _ => "unknown".to_string(),
    }
}

fn mime_for(path: &Path, bytes: &[u8]) -> &'static str {
    let format = sniff_format(path).or_else(|| format_from_extension(path));
    match format {
        Some(ImageFormat::Png) => "image/png",
        Some(ImageFormat::Jpeg) => "image/jpeg",
        Some(ImageFormat::WebP) => "image/webp",
        Some(ImageFormat::Gif) => "image/gif",
        Some(ImageFormat::Tiff) => "image/tiff",
        Some(ImageFormat::Ico) => "image/x-icon",
        Some(ImageFormat::Bmp) => "image/bmp",
        Some(ImageFormat::Avif) => "image/avif",
        Some(ImageFormat::Svg) => "image/svg+xml",
        None => {
            if bytes.starts_with(b"%PDF") {
                "application/pdf"
            } else {
                "application/octet-stream"
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Publishing
// ---------------------------------------------------------------------------

fn publish_bytes(bytes: &[u8], output_path: &Path) -> Result<u64, AppError> {
    let parent = output_path.parent().unwrap_or(Path::new(""));
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?;
    temp.write_all(bytes)
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?;
    let size = temp
        .as_file()
        .metadata()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?
        .len();
    temp.persist_noclobber(output_path).map_err(|_| {
        if output_path.exists() {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("output file already exists: {}", output_path.display()),
            )
        } else {
            AppError::new(
                AppErrorCode::Io,
                format!("failed to publish output: {}", output_path.display()),
            )
        }
    })?;
    Ok(size)
}

// ---------------------------------------------------------------------------
// Compress
// ---------------------------------------------------------------------------

fn compress(
    input: &Path,
    output: &Path,
    quality: u8,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    if !(1..=100).contains(&quality) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "quality must be between 1 and 100",
        ));
    }
    let format = input_format(input).ok_or_else(|| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("unsupported input format: {}", input.display()),
        )
    })?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "compression supports PNG, JPEG and WebP images",
        ));
    }

    let img = decode_image(input, cancel)?;
    let (width, height) = img.dimensions();
    let encoded = match format {
        ImageFormat::Png => encode_png_lossless(&img)?,
        ImageFormat::Jpeg => encode_jpeg_bytes(&img, quality)?,
        ImageFormat::WebP => encode_webp_lossless_bytes(&img)?,
        _ => unreachable!("format checked above"),
    };
    let original =
        std::fs::read(input).map_err(|error| AppError::from_io_with_path(&error, input))?;
    // Compression never grows a file: when re-encoding is larger, the original
    // bytes are kept untouched. This is real behaviour, reported via sizes.
    let bytes = if encoded.len() < original.len() {
        encoded
    } else {
        original
    };
    let output_size_bytes = publish_bytes(&bytes, output)?;
    Ok(Processed {
        format,
        width,
        height,
        output_size_bytes,
    })
}

fn png_error(error: impl std::fmt::Display) -> AppError {
    AppError::new(AppErrorCode::Io, format!("PNG encode failed: {error}"))
}

fn encode_png_lossless(img: &DynamicImage) -> Result<Vec<u8>, AppError> {
    let rgba = img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::High);
        encoder.set_filter(png::Filter::Adaptive);
        let mut writer = encoder.write_header().map_err(png_error)?;
        writer.write_image_data(&rgba).map_err(png_error)?;
        writer.finish().map_err(png_error)?;
    }
    Ok(out)
}

fn encode_jpeg_bytes(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::new();
    let rgb = img.to_rgb8();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder.encode_image(&rgb)?;
    Ok(out)
}

fn encode_webp_lossless_bytes(img: &DynamicImage) -> Result<Vec<u8>, AppError> {
    use image::ImageEncoder;
    let mut out = Vec::new();
    let rgba = img.to_rgba8();
    let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut out);
    encoder.write_image(
        &rgba,
        rgba.width(),
        rgba.height(),
        image::ColorType::Rgba8.into(),
    )?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// Crop
// ---------------------------------------------------------------------------

fn crop(
    input: &Path,
    output: &Path,
    spec: &CropSpec,
    quality: u8,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    spec.validate()?;
    let img = decode_image(input, cancel)?;
    let (width, height) = img.dimensions();
    let (x, y, crop_width, crop_height) = crop_rect(width, height, spec)?;
    let cropped = image::imageops::crop_imm(&img, x, y, crop_width, crop_height).to_image();
    let format = preserved_output_format(input);
    let output_size_bytes = encode_and_publish(
        DynamicImage::ImageRgba8(cropped),
        format,
        output,
        Some(quality),
        cancel,
    )?;
    Ok(Processed {
        format,
        width: crop_width,
        height: crop_height,
        output_size_bytes,
    })
}

/// Pure crop-rectangle math, separated so the UI preview and the batch share
/// exactly one implementation.
pub fn crop_rect(
    image_width: u32,
    image_height: u32,
    spec: &CropSpec,
) -> Result<(u32, u32, u32, u32), AppError> {
    if image_width == 0 || image_height == 0 {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "image has no pixels to crop",
        ));
    }
    spec.validate()?;
    match spec.mode {
        CropMode::Free => {
            let x = (spec.x / 100.0 * f64::from(image_width)).round() as u32;
            let y = (spec.y / 100.0 * f64::from(image_height)).round() as u32;
            let width = (spec.width / 100.0 * f64::from(image_width)).round() as u32;
            let height = (spec.height / 100.0 * f64::from(image_height)).round() as u32;
            let x = x.min(image_width - 1);
            let y = y.min(image_height - 1);
            let width = width.max(1).min(image_width - x);
            let height = height.max(1).min(image_height - y);
            Ok((x, y, width, height))
        }
        CropMode::Aspect => {
            let ratio = spec.aspect_width / spec.aspect_height;
            let image_ratio = f64::from(image_width) / f64::from(image_height);
            let (width, height) = if image_ratio > ratio {
                (
                    (f64::from(image_height) * ratio).round() as u32,
                    image_height,
                )
            } else {
                (image_width, (f64::from(image_width) / ratio).round() as u32)
            };
            let width = width.clamp(1, image_width);
            let height = height.clamp(1, image_height);
            let (fx, fy) = spec.anchor.factors();
            let x = ((image_width - width) as f64 * fx).round() as u32;
            let y = ((image_height - height) as f64 * fy).round() as u32;
            Ok((x, y, width, height))
        }
    }
}

/// A small PNG data-URL preview of the crop result for the first queued file.
pub fn crop_preview(path: &Path, spec: &CropSpec) -> Result<String, AppError> {
    validate_read_path(path)?;
    spec.validate()?;
    let cancel = AtomicBool::new(false);
    let img = decode_image_with_svg_width(path, Some(1200), &cancel)?;
    let (width, height) = img.dimensions();
    let (x, y, crop_width, crop_height) = crop_rect(width, height, spec)?;
    let cropped = image::imageops::crop_imm(&img, x, y, crop_width, crop_height).to_image();
    let preview = DynamicImage::ImageRgba8(cropped).thumbnail(480, 480);
    let mut buffer = Vec::new();
    preview.write_to(&mut Cursor::new(&mut buffer), image::ImageFormat::Png)?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(buffer)
    ))
}

// ---------------------------------------------------------------------------
// Watermark
// ---------------------------------------------------------------------------

fn watermark(
    input: &Path,
    output: &Path,
    spec: &WatermarkSpec,
    quality: u8,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    spec.validate()?;
    let mut base = decode_image(input, cancel)?.to_rgba8();
    let (width, height) = base.dimensions();

    match spec.kind {
        WatermarkKind::Text => {
            draw_text_watermark(&mut base, spec)?;
        }
        WatermarkKind::Image => {
            draw_image_watermark(&mut base, spec, cancel)?;
        }
    }

    let format = preserved_output_format(input);
    let output_size_bytes = encode_and_publish(
        DynamicImage::ImageRgba8(base),
        format,
        output,
        Some(quality),
        cancel,
    )?;
    Ok(Processed {
        format,
        width,
        height,
        output_size_bytes,
    })
}

fn parse_hex_color(value: Option<&str>) -> Result<[u8; 3], AppError> {
    let text = value.unwrap_or("#FFFFFF").trim().trim_start_matches('#');
    if text.len() != 6 || !text.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "watermark color must be a hex value such as #FFFFFF",
        ));
    }
    let parse = |range: std::ops::Range<usize>| {
        u8::from_str_radix(&text[range], 16).map_err(|_| {
            AppError::new(
                AppErrorCode::InvalidInput,
                "watermark color must be a hex value such as #FFFFFF",
            )
        })
    };
    Ok([parse(0..2)?, parse(2..4)?, parse(4..6)?])
}

fn font_size_px(min_dimension: u32, percent: f64) -> f32 {
    ((f64::from(min_dimension) * percent / 100.0).round() as f32).max(8.0)
}

fn candidate_font_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(custom) = std::env::var("OMNITOOLS_FONT_PATH")
        && !custom.trim().is_empty()
    {
        paths.push(PathBuf::from(custom));
    }
    #[cfg(target_os = "windows")]
    {
        let windows = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".to_string());
        for name in ["segoeui.ttf", "arial.ttf", "calibri.ttf", "tahoma.ttf"] {
            paths.push(Path::new(&windows).join("Fonts").join(name));
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        for path in [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/liberation-sans/LiberationSans-Regular.ttf",
        ] {
            paths.push(PathBuf::from(path));
        }
    }
    paths
}

fn load_system_font() -> Result<FontArc, AppError> {
    for path in candidate_font_paths() {
        if !path.is_file() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        if let Ok(font) = FontArc::try_from_vec(bytes) {
            return Ok(font);
        }
    }
    Err(AppError::new(
        AppErrorCode::NotFound,
        "no usable system font was found for the text watermark. Set OMNITOOLS_FONT_PATH to a .ttf/.otf file and retry.",
    ))
}

fn anchor_offset(canvas: u32, item: u32, factor: f64, margin: u32) -> i64 {
    if item >= canvas {
        return 0;
    }
    let free = canvas - item;
    let margin = margin.min(free / 2);
    let offset = margin + ((free - margin * 2) as f64 * factor).round() as u32;
    i64::from(offset)
}

fn draw_text_watermark(base: &mut RgbaImage, spec: &WatermarkSpec) -> Result<(), AppError> {
    let text = spec.text.as_deref().unwrap_or("").trim();
    let color = parse_hex_color(spec.color.as_deref())?;
    let font = load_system_font()?;
    let (width, height) = base.dimensions();
    let scale = PxScale::from(font_size_px(width.min(height), spec.font_size_percent));
    let (text_width, text_height) = imageproc::drawing::text_size(scale, &font, text);
    if text_width == 0 || text_height == 0 {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the watermark text rendered no visible glyphs",
        ));
    }
    let margin = (f64::from(width.min(height)) * spec.margin_percent / 100.0).round() as u32;
    let (fx, fy) = spec.position.factors();
    let x = anchor_offset(width, text_width, fx, margin);
    let y = anchor_offset(height, text_height, fy, margin);
    let alpha = (spec.opacity.clamp(0.0, 100.0) / 100.0 * 255.0).round() as u8;
    imageproc::drawing::draw_text_mut(
        base,
        Rgba([color[0], color[1], color[2], alpha]),
        x as i32,
        y as i32,
        scale,
        &font,
        text,
    );
    Ok(())
}

fn draw_image_watermark(
    base: &mut RgbaImage,
    spec: &WatermarkSpec,
    cancel: &AtomicBool,
) -> Result<(), AppError> {
    let stamp_path = PathBuf::from(
        spec.image_path
            .as_deref()
            .map(str::trim)
            .unwrap_or_default(),
    );
    validate_read_path(&stamp_path)?;
    let stamp = decode_image(&stamp_path, cancel)?;
    let (base_width, base_height) = base.dimensions();
    let target_width = ((f64::from(base_width) * spec.image_scale_percent / 100.0).round() as u32)
        .max(1)
        .min(base_width);
    let stamp_width = stamp.width();
    let stamp_height = stamp.height();
    if stamp_width == 0 || stamp_height == 0 {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "watermark image has no pixels",
        ));
    }
    let mut target_height = ((f64::from(target_width) * f64::from(stamp_height)
        / f64::from(stamp_width))
    .round() as u32)
        .max(1);
    let target_width = if target_height > base_height {
        let scaled = ((f64::from(base_height) * f64::from(target_width) / f64::from(target_height))
            .round() as u32)
            .max(1);
        target_height = base_height;
        scaled
    } else {
        target_width
    };

    let resized = image::imageops::resize(
        &stamp.to_rgba8(),
        target_width,
        target_height,
        image::imageops::FilterType::Lanczos3,
    );
    let margin =
        (f64::from(base_width.min(base_height)) * spec.margin_percent / 100.0).round() as u32;
    let (fx, fy) = spec.position.factors();
    let x = anchor_offset(base_width, target_width, fx, margin);
    let y = anchor_offset(base_height, target_height, fy, margin);
    composite_over(base, &resized, x, y, (spec.opacity / 100.0) as f32);
    Ok(())
}

fn composite_over(base: &mut RgbaImage, overlay: &RgbaImage, x: i64, y: i64, opacity: f32) {
    let (base_width, base_height) = base.dimensions();
    let opacity = opacity.clamp(0.0, 1.0);
    for (ox, oy, pixel) in overlay.enumerate_pixels() {
        let px = x + i64::from(ox);
        let py = y + i64::from(oy);
        if px < 0 || py < 0 || px >= i64::from(base_width) || py >= i64::from(base_height) {
            continue;
        }
        let src_alpha = f32::from(pixel[3]) / 255.0 * opacity;
        if src_alpha <= 0.0 {
            continue;
        }
        let dst = base.get_pixel_mut(px as u32, py as u32);
        let dst_alpha = f32::from(dst[3]) / 255.0;
        let out_alpha = src_alpha + dst_alpha * (1.0 - src_alpha);
        if out_alpha <= 0.0 {
            continue;
        }
        for channel in 0..3 {
            let src = f32::from(pixel[channel]);
            let dst_channel = f32::from(dst[channel]);
            let value = (src * src_alpha + dst_channel * dst_alpha * (1.0 - src_alpha)) / out_alpha;
            dst[channel] = value.round().clamp(0.0, 255.0) as u8;
        }
        dst[3] = (out_alpha * 255.0).round().clamp(0.0, 255.0) as u8;
    }
}

// ---------------------------------------------------------------------------
// Metadata inspection
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataEntry {
    pub group: String,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MetadataReport {
    pub path: PathBuf,
    pub format: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub file_size_bytes: u64,
    pub entries: Vec<MetadataEntry>,
    pub strippable: bool,
    pub note: Option<String>,
    pub error: Option<AppError>,
}

impl MetadataReport {
    fn failed(path: &Path, format: String, error: AppError) -> Self {
        Self {
            path: path.to_path_buf(),
            format,
            width: None,
            height: None,
            file_size_bytes: 0,
            entries: Vec::new(),
            strippable: false,
            note: None,
            error: Some(error),
        }
    }
}

/// Reads metadata for every input. Failures are per-file reports, not a batch
/// rejection, so one corrupt file never hides the others.
pub fn inspect_metadata(paths: &[String]) -> Vec<MetadataReport> {
    paths
        .iter()
        .map(|path| inspect_one(Path::new(path)))
        .collect()
}

fn inspect_one(path: &Path) -> MetadataReport {
    let format = format_name(path);
    if let Err(error) = validate_read_path(path) {
        return MetadataReport::failed(path, format, error);
    }
    let file_size_bytes = std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let dimensions = image_dimensions(path);
    let (width, height) = match dimensions {
        Ok((width, height)) => (Some(width), Some(height)),
        Err(error) => {
            return MetadataReport {
                path: path.to_path_buf(),
                format,
                width: None,
                height: None,
                file_size_bytes,
                entries: Vec::new(),
                strippable: false,
                note: None,
                error: Some(error),
            };
        }
    };

    let detected = input_format(path);
    let strippable = matches!(
        detected,
        Some(ImageFormat::Jpeg) | Some(ImageFormat::Png) | Some(ImageFormat::WebP)
    );
    let mut entries = Vec::new();
    let mut note = None;

    let read_result: Result<(), AppError> = (|| {
        let mut file =
            File::open(path).map_err(|error| AppError::from_io_with_path(&error, path))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|error| AppError::from_io_with_path(&error, path))?;
        match detected {
            Some(ImageFormat::Jpeg) => collect_jpeg_metadata(&bytes, &mut entries),
            Some(ImageFormat::Png) => collect_png_metadata(&bytes, &mut entries),
            Some(ImageFormat::WebP) => collect_webp_metadata(&bytes, &mut entries),
            _ => {
                note = Some(
                    "Deep metadata reading supports JPEG, PNG and WebP. Basic file information is shown for this format."
                        .to_string(),
                );
            }
        }
        Ok(())
    })();

    match read_result {
        Ok(()) => MetadataReport {
            path: path.to_path_buf(),
            format,
            width,
            height,
            file_size_bytes,
            entries,
            strippable,
            note,
            error: None,
        },
        Err(error) => MetadataReport {
            path: path.to_path_buf(),
            format,
            width,
            height,
            file_size_bytes,
            entries,
            strippable,
            note,
            error: Some(error),
        },
    }
}

fn image_dimensions(path: &Path) -> Result<(u32, u32), AppError> {
    if matches!(input_format(path), Some(ImageFormat::Svg)) {
        let data =
            std::fs::read(path).map_err(|error| AppError::from_io_with_path(&error, path))?;
        let options = resvg::usvg::Options {
            resources_dir: path.parent().map(|parent| parent.to_path_buf()),
            ..resvg::usvg::Options::default()
        };
        let font_resolver = resvg::usvg::FontdbResolver::system();
        let resolvers = resvg::usvg::Resolvers {
            font: &font_resolver,
            ..resvg::usvg::Resolvers::default()
        };
        let tree = resvg::usvg::Tree::from_data(&data, &options, &resolvers).map_err(|error| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("invalid SVG {}: {error}", path.display()),
            )
        })?;
        let size = tree.size();
        return Ok((
            size.width().max(1.0).round() as u32,
            size.height().max(1.0).round() as u32,
        ));
    }
    if matches!(input_format(path), Some(ImageFormat::Avif)) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "AVIF dimensions cannot be read: no AV1 decoder is bundled",
        ));
    }
    let reader = image::ImageReader::open(path)
        .map_err(|error| AppError::from_io_with_path(&error, path))?
        .with_guessed_format()
        .map_err(|error| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("cannot read image header: {} ({error})", path.display()),
            )
        })?;
    reader.into_dimensions().map_err(|error| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("cannot read image dimensions: {} ({error})", path.display()),
        )
    })
}

fn collect_jpeg_metadata(bytes: &[u8], entries: &mut Vec<MetadataEntry>) {
    let mut has_exif = false;
    for payload in jpeg_app_payloads(bytes) {
        if payload.starts_with(b"Exif\0\0") {
            has_exif = true;
            let exif_bytes = payload[6..].to_vec();
            collect_exif(exif_bytes, entries);
        } else if payload.starts_with(b"http://ns.adobe.com/xap/1.0/") {
            entries.push(MetadataEntry {
                group: "JPEG".to_string(),
                key: "XMP".to_string(),
                value: format!("XMP packet present ({} bytes)", payload.len()),
            });
        } else if payload.starts_with(b"Photoshop 3.0") {
            entries.push(MetadataEntry {
                group: "JPEG".to_string(),
                key: "IPTC / Photoshop".to_string(),
                value: format!("IPTC block present ({} bytes)", payload.len()),
            });
        }
    }
    if !has_exif {
        entries.push(MetadataEntry {
            group: "JPEG".to_string(),
            key: "EXIF".to_string(),
            value: "No EXIF block".to_string(),
        });
    }
}

fn collect_exif(exif_bytes: Vec<u8>, entries: &mut Vec<MetadataEntry>) {
    let reader = exif::Reader::new();
    let Ok(exif) = reader.read_raw(exif_bytes) else {
        entries.push(MetadataEntry {
            group: "EXIF".to_string(),
            key: "Block".to_string(),
            value: "EXIF block present but could not be parsed".to_string(),
        });
        return;
    };
    for field in exif.fields() {
        let value = field.display_value().with_unit(&exif).to_string();
        if value.trim().is_empty() {
            continue;
        }
        entries.push(MetadataEntry {
            group: "EXIF".to_string(),
            key: field.tag.to_string(),
            value,
        });
    }
}

fn collect_png_metadata(bytes: &[u8], entries: &mut Vec<MetadataEntry>) {
    let mut pos = 8usize;
    let mut found_any = false;
    while pos + 8 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap_or([0; 4])) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let Some(end) = pos
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
        else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        let data = &bytes[pos + 8..pos + 8 + length];
        match kind {
            b"tEXt" => {
                found_any = true;
                if let Some((key, value)) = split_nul(data) {
                    entries.push(MetadataEntry {
                        group: "PNG".to_string(),
                        key: format!("Text: {key}"),
                        value: truncate_text(value, 500),
                    });
                }
            }
            b"zTXt" => {
                found_any = true;
                if let Some((key, value)) = split_nul(data) {
                    entries.push(MetadataEntry {
                        group: "PNG".to_string(),
                        key: format!("Compressed text: {key}"),
                        value: format!("zlib-compressed text ({} bytes)", value.len()),
                    });
                }
            }
            b"iTXt" => {
                found_any = true;
                if let Some((key, value)) = parse_itxt(data) {
                    entries.push(MetadataEntry {
                        group: "PNG".to_string(),
                        key: format!("International text: {key}"),
                        value,
                    });
                }
            }
            b"eXIf" => {
                found_any = true;
                collect_exif(data.to_vec(), entries);
            }
            b"tIME" if data.len() >= 7 => {
                found_any = true;
                entries.push(MetadataEntry {
                    group: "PNG".to_string(),
                    key: "Modification time".to_string(),
                    value: format!(
                        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
                        u16::from_be_bytes([data[0], data[1]]),
                        data[2],
                        data[3],
                        data[4],
                        data[5],
                        data[6]
                    ),
                });
            }
            b"IEND" => break,
            _ => {}
        }
        pos = end;
    }
    if !found_any {
        entries.push(MetadataEntry {
            group: "PNG".to_string(),
            key: "Text / EXIF".to_string(),
            value: "No textual metadata found".to_string(),
        });
    }
}

fn collect_webp_metadata(bytes: &[u8], entries: &mut Vec<MetadataEntry>) {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return;
    }
    let mut pos = 12usize;
    let mut found = false;
    while pos + 8 <= bytes.len() {
        let kind = &bytes[pos..pos + 4];
        let length =
            u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap_or([0; 4])) as usize;
        let Some(end) = pos
            .checked_add(8)
            .and_then(|value| value.checked_add(length))
        else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        let data = &bytes[pos + 8..end];
        match kind {
            b"EXIF" => {
                found = true;
                // Some writers prefix the TIFF payload with the JPEG-style
                // `Exif\0\0` marker; tolerate both layouts.
                let exif_bytes = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
                collect_exif(exif_bytes.to_vec(), entries);
            }
            b"XMP " => {
                found = true;
                entries.push(MetadataEntry {
                    group: "WebP".to_string(),
                    key: "XMP".to_string(),
                    value: format!("XMP packet present ({} bytes)", data.len()),
                });
            }
            b"ICCP" => {
                found = true;
                entries.push(MetadataEntry {
                    group: "WebP".to_string(),
                    key: "ICC profile".to_string(),
                    value: format!("{} bytes", data.len()),
                });
            }
            _ => {}
        }
        pos = end + (length & 1);
    }
    if !found {
        entries.push(MetadataEntry {
            group: "WebP".to_string(),
            key: "EXIF / XMP".to_string(),
            value: "No embedded metadata found".to_string(),
        });
    }
}

fn jpeg_app_payloads(bytes: &[u8]) -> Vec<&[u8]> {
    let mut payloads = Vec::new();
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return payloads;
    }
    let mut pos = 2usize;
    while pos + 4 <= bytes.len() {
        if bytes[pos] != 0xFF {
            break;
        }
        let mut marker_pos = pos;
        while marker_pos < bytes.len() && bytes[marker_pos] == 0xFF {
            marker_pos += 1;
        }
        if marker_pos >= bytes.len() {
            break;
        }
        let marker = bytes[marker_pos];
        if marker == 0xDA || marker == 0xD9 {
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            pos = marker_pos + 1;
            continue;
        }
        if marker_pos + 2 >= bytes.len() {
            break;
        }
        let length = u16::from_be_bytes([bytes[marker_pos + 1], bytes[marker_pos + 2]]) as usize;
        if length < 2 || marker_pos + 1 + length > bytes.len() {
            break;
        }
        let start = marker_pos + 3;
        let end = marker_pos + 1 + length;
        if matches!(marker, 0xE1 | 0xED | 0xFE) {
            payloads.push(&bytes[start..end]);
        }
        pos = end;
    }
    payloads
}

fn split_nul(data: &[u8]) -> Option<(&str, &[u8])> {
    let index = data.iter().position(|byte| *byte == 0)?;
    let key = std::str::from_utf8(&data[..index]).ok()?;
    Some((key, &data[index + 1..]))
}

fn parse_itxt(data: &[u8]) -> Option<(&str, String)> {
    let keyword_end = data.iter().position(|byte| *byte == 0)?;
    let key = std::str::from_utf8(&data[..keyword_end]).ok()?;
    let rest = &data[keyword_end + 1..];
    if rest.len() < 2 {
        return None;
    }
    let compressed = rest[0] != 0;
    let mut cursor = 2usize;
    let language_end = rest[cursor..].iter().position(|byte| *byte == 0)?;
    cursor += language_end + 1;
    let translated_end = rest[cursor..].iter().position(|byte| *byte == 0)?;
    cursor += translated_end + 1;
    let text = &rest[cursor..];
    if compressed {
        return Some((
            key,
            format!("compressed international text ({} bytes)", text.len()),
        ));
    }
    Some((key, truncate_text(text, 500)))
}

fn truncate_text(value: &[u8], limit: usize) -> String {
    let text = String::from_utf8_lossy(value).trim().to_string();
    if text.chars().count() <= limit {
        text
    } else {
        let truncated: String = text.chars().take(limit).collect();
        format!("{truncated}…")
    }
}

// ---------------------------------------------------------------------------
// Metadata stripping (byte-level; pixels untouched)
// ---------------------------------------------------------------------------

fn strip_metadata_file(
    input: &Path,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    let format = input_format(input).ok_or_else(|| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("unsupported input format: {}", input.display()),
        )
    })?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    ) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "metadata stripping supports JPEG, PNG and WebP images",
        ));
    }
    let (width, height) = image_dimensions(input)?;
    let bytes = std::fs::read(input).map_err(|error| AppError::from_io_with_path(&error, input))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let stripped = match format {
        ImageFormat::Jpeg => strip_jpeg(&bytes)?,
        ImageFormat::Png => strip_png(&bytes)?,
        ImageFormat::WebP => strip_webp(&bytes)?,
        _ => unreachable!("format checked above"),
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let output_size_bytes = publish_bytes(&stripped, output)?;
    Ok(Processed {
        format,
        width,
        height,
        output_size_bytes,
    })
}

fn canceled_error() -> AppError {
    AppError::new(AppErrorCode::Canceled, "canceled")
}

fn corrupt(what: &str) -> AppError {
    AppError::new(
        AppErrorCode::InvalidInput,
        format!("{what} is malformed and cannot be stripped safely"),
    )
}

/// Removes EXIF/XMP/IPTC/comment segments from JPEG without re-encoding the
/// pixel stream. APP0 (JFIF) and APP2 (ICC colour profile) are kept so colours
/// and baseline decoding stay correct.
pub fn strip_jpeg(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    if bytes.len() < 2 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err(corrupt("JPEG"));
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[0..2]);
    let mut pos = 2usize;
    loop {
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] != 0xFF {
            return Err(corrupt("JPEG"));
        }
        let mut marker_pos = pos;
        while marker_pos < bytes.len() && bytes[marker_pos] == 0xFF {
            marker_pos += 1;
        }
        if marker_pos >= bytes.len() {
            return Err(corrupt("JPEG"));
        }
        let marker = bytes[marker_pos];
        if marker == 0xD9 {
            out.extend_from_slice(&bytes[pos..]);
            break;
        }
        if marker == 0xDA {
            // Start of scan: copy the entropy-coded data verbatim.
            out.extend_from_slice(&bytes[pos..]);
            break;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            out.extend_from_slice(&bytes[pos..marker_pos + 1]);
            pos = marker_pos + 1;
            continue;
        }
        if marker_pos + 2 >= bytes.len() {
            return Err(corrupt("JPEG"));
        }
        let length = u16::from_be_bytes([bytes[marker_pos + 1], bytes[marker_pos + 2]]) as usize;
        if length < 2 || marker_pos + 1 + length > bytes.len() {
            return Err(corrupt("JPEG"));
        }
        let end = marker_pos + 1 + length;
        let drop = matches!(marker, 0xE1 | 0xED | 0xFE);
        if !drop {
            out.extend_from_slice(&bytes[pos..end]);
        }
        pos = end;
    }
    Ok(out)
}

/// Drops PNG textual/EXIF/time chunks, preserving every critical chunk and
/// colour chunk. Existing CRCs remain valid because chunks are copied whole.
pub fn strip_png(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
    if bytes.len() < 8 || &bytes[0..8] != SIGNATURE {
        return Err(corrupt("PNG"));
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(SIGNATURE);
    let mut pos = 8usize;
    let mut saw_end = false;
    while pos + 8 <= bytes.len() {
        let length = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap_or([0; 4])) as usize;
        let kind = &bytes[pos + 4..pos + 8];
        let Some(end) = pos
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
        else {
            return Err(corrupt("PNG"));
        };
        if end > bytes.len() {
            return Err(corrupt("PNG"));
        }
        if !matches!(kind, b"tEXt" | b"zTXt" | b"iTXt" | b"eXIf" | b"tIME") {
            out.extend_from_slice(&bytes[pos..end]);
        }
        if kind == b"IEND" {
            saw_end = true;
            break;
        }
        pos = end;
    }
    if !saw_end {
        return Err(corrupt("PNG"));
    }
    Ok(out)
}

/// Drops WebP EXIF/XMP chunks and clears their VP8X feature flags. ICC and
/// animation data are preserved.
pub fn strip_webp(bytes: &[u8]) -> Result<Vec<u8>, AppError> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Err(corrupt("WebP"));
    }
    let mut chunks: Vec<u8> = Vec::new();
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let kind = &bytes[pos..pos + 4];
        let length =
            u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap_or([0; 4])) as usize;
        let Some(end) = pos
            .checked_add(8)
            .and_then(|value| value.checked_add(length))
        else {
            return Err(corrupt("WebP"));
        };
        if end > bytes.len() {
            return Err(corrupt("WebP"));
        }
        let payload = &bytes[pos + 8..end];
        if kind == b"VP8X" && !payload.is_empty() {
            let mut data = payload.to_vec();
            // Bits: ICC 0x20, alpha 0x10, EXIF 0x08, XMP 0x04, animation 0x02.
            data[0] &= !0x0C;
            chunks.extend_from_slice(b"VP8X");
            chunks.extend_from_slice(&(data.len() as u32).to_le_bytes());
            chunks.extend_from_slice(&data);
            if data.len() % 2 == 1 {
                chunks.push(0);
            }
        } else if kind != b"EXIF" && kind != b"XMP " {
            chunks.extend_from_slice(kind);
            chunks.extend_from_slice(&(length as u32).to_le_bytes());
            chunks.extend_from_slice(payload);
            if length % 2 == 1 {
                chunks.push(0);
            }
        }
        pos = end + (length & 1);
    }
    let mut out = Vec::with_capacity(12 + chunks.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(4u32 + chunks.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&chunks);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Favicon
// ---------------------------------------------------------------------------

fn favicon(input: &Path, output: &Path, cancel: &AtomicBool) -> Result<Processed, AppError> {
    let img = decode_image(input, cancel)?;
    let (width, height) = img.dimensions();
    let side = width.min(height).max(1);
    let x = (width - side) / 2;
    let y = (height - side) / 2;
    let square = image::imageops::crop_imm(&img, x, y, side, side).to_image();

    let mut sizes: Vec<u32> = [16u32, 32, 48, 256]
        .into_iter()
        .filter(|size| *size <= side)
        .collect();
    if sizes.is_empty() {
        // Smaller than the smallest standard icon: keep the native size once
        // instead of inventing pixels by upscaling.
        sizes.push(side);
    }
    let largest = sizes.last().copied().unwrap_or(side);

    let mut directory = ico::IconDir::new(ico::ResourceType::Icon);
    for size in sizes {
        if cancel.load(Ordering::Relaxed) {
            return Err(canceled_error());
        }
        let resized =
            image::imageops::resize(&square, size, size, image::imageops::FilterType::Lanczos3);
        let icon = ico::IconImage::from_rgba_data(size, size, resized.into_raw());
        let entry = ico::IconDirEntry::encode(&icon).map_err(|error| {
            AppError::new(AppErrorCode::Io, format!("ICO encode failed: {error}"))
        })?;
        directory.add_entry(entry);
    }

    let parent = output.parent().unwrap_or(Path::new(""));
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?;
    directory
        .write(temp.as_file_mut())
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("ICO write failed: {error}")))?;
    temp.as_file_mut()
        .sync_all()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?;
    let output_size_bytes = temp
        .as_file()
        .metadata()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("{error}")))?
        .len();
    temp.persist_noclobber(output).map_err(|_| {
        if output.exists() {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("output file already exists: {}", output.display()),
            )
        } else {
            AppError::new(
                AppErrorCode::Io,
                format!("failed to publish output: {}", output.display()),
            )
        }
    })?;
    Ok(Processed {
        format: ImageFormat::Ico,
        width: largest,
        height: largest,
        output_size_bytes,
    })
}

// ---------------------------------------------------------------------------
// Base64 data URI
// ---------------------------------------------------------------------------

fn base64_encode_file(
    input: &Path,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    let bytes = std::fs::read(input).map_err(|error| AppError::from_io_with_path(&error, input))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let mime = mime_for(input, &bytes);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let text = format!("data:{mime};base64,{encoded}");
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let output_size_bytes = publish_bytes(text.as_bytes(), output)?;
    let (width, height) = image_dimensions(input).unwrap_or((0, 0));
    Ok(Processed {
        format: input_format(input).unwrap_or(ImageFormat::Png),
        width,
        height,
        output_size_bytes,
    })
}

fn base64_decode_file(
    input: &Path,
    output: &Path,
    cancel: &AtomicBool,
) -> Result<Processed, AppError> {
    let text = std::fs::read_to_string(input)
        .map_err(|error| AppError::from_io_with_path(&error, input))?;
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let bytes = decode_base64_text(&text)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(canceled_error());
    }
    let (format, width, height) = decoded_image_info(&bytes)?;
    let output_size_bytes = publish_bytes(&bytes, output)?;
    Ok(Processed {
        format,
        width,
        height,
        output_size_bytes,
    })
}

/// Decodes a plain base64 payload or a data URI, tolerating whitespace and
/// URL-safe alphabets. Pure so it is covered by unit tests.
pub fn decode_base64_text(text: &str) -> Result<Vec<u8>, AppError> {
    let trimmed = text.trim();
    let payload = if trimmed.starts_with("data:") {
        match trimmed.find(',') {
            Some(index) => trimmed[index + 1..].trim(),
            None => {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "malformed data URI: no comma before the base64 payload",
                ));
            }
        }
    } else {
        trimmed
    };
    let compact: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the file contains no base64 data",
        ));
    }
    for engine in [
        &base64::engine::general_purpose::STANDARD,
        &base64::engine::general_purpose::STANDARD_NO_PAD,
        &base64::engine::general_purpose::URL_SAFE,
        &base64::engine::general_purpose::URL_SAFE_NO_PAD,
    ] {
        if let Ok(bytes) = engine.decode(&compact)
            && !bytes.is_empty()
        {
            return Ok(bytes);
        }
    }
    Err(AppError::new(
        AppErrorCode::InvalidInput,
        "the text is not valid base64 data",
    ))
}

fn decoded_image_info(bytes: &[u8]) -> Result<(ImageFormat, u32, u32), AppError> {
    let format = sniff_bytes_format(bytes).ok_or_else(|| {
        AppError::new(
            AppErrorCode::InvalidInput,
            "decoded data is not a recognised image (PNG, JPEG, WebP, GIF, BMP, TIFF or SVG)",
        )
    })?;
    if format == ImageFormat::Avif {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "decoded AVIF data cannot be inspected: no AV1 decoder is bundled",
        ));
    }
    if format == ImageFormat::Svg {
        let options = resvg::usvg::Options::default();
        let font_resolver = resvg::usvg::FontdbResolver::system();
        let resolvers = resvg::usvg::Resolvers {
            font: &font_resolver,
            ..resvg::usvg::Resolvers::default()
        };
        let tree = resvg::usvg::Tree::from_data(bytes, &options, &resolvers).map_err(|error| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("decoded SVG is invalid: {error}"),
            )
        })?;
        let size = tree.size();
        return Ok((
            format,
            size.width().max(1.0).round() as u32,
            size.height().max(1.0).round() as u32,
        ));
    }
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("decode failed: {error}"),
            )
        })?;
    let (width, height) = reader.into_dimensions().map_err(|error| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("decoded data is not a readable image: {error}"),
        )
    })?;
    Ok((format, width, height))
}

fn sniff_bytes_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF8") {
        return Some(ImageFormat::Gif);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        return Some(ImageFormat::Tiff);
    }
    if bytes.starts_with(b"RIFF") && bytes.len() >= 12 && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::WebP);
    }
    if bytes.starts_with(&[0x00, 0x00, 0x01, 0x00]) {
        return Some(ImageFormat::Ico);
    }
    if bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && (bytes[8..12] == *b"avif" || bytes[8..12] == *b"avis")
    {
        return Some(ImageFormat::Avif);
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg")) {
        return Some(ImageFormat::Svg);
    }
    None
}

fn decoded_extension(path: &Path) -> Result<&'static str, AppError> {
    let text =
        std::fs::read_to_string(path).map_err(|error| AppError::from_io_with_path(&error, path))?;
    let bytes = decode_base64_text(&text)?;
    let (format, _, _) = decoded_image_info(&bytes)?;
    Ok(format.extension())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    fn temp_png(dir: &Path, name: &str, width: u32, height: u32, rgba: [u8; 4]) -> PathBuf {
        let path = dir.join(name);
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgba);
        }
        let file = File::create(&path).expect("create png");
        image::codecs::png::PngEncoder::new(file)
            .write_image(&pixels, width, height, image::ColorType::Rgba8.into())
            .expect("encode png");
        path
    }

    fn free_crop(x: f64, y: f64, width: f64, height: f64) -> CropSpec {
        CropSpec {
            mode: CropMode::Free,
            x,
            y,
            width,
            height,
            aspect_width: 1.0,
            aspect_height: 1.0,
            anchor: Anchor::Center,
        }
    }

    /// A real 2×2 PNG with one injected tEXt chunk before IEND.
    fn png_with_text_chunk() -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for byte in bytes {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    let mask = (crc & 1).wrapping_neg();
                    crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
                }
            }
            !crc
        }

        let mut png_bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_bytes, 2, 2);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().expect("header");
            writer.write_image_data(&[255u8; 16]).expect("pixels");
            writer.finish().expect("finish");
        }
        let text_payload = b"Comment\0hello";
        let mut with_text = Vec::new();
        with_text.extend_from_slice(&png_bytes[0..8]);
        let mut pos = 8usize;
        while pos + 12 <= png_bytes.len() {
            let length = u32::from_be_bytes(png_bytes[pos..pos + 4].try_into().unwrap()) as usize;
            let end = pos + 12 + length;
            let kind = &png_bytes[pos + 4..pos + 8];
            if kind == b"IEND" {
                let mut chunk = Vec::new();
                chunk.extend_from_slice(b"tEXt");
                chunk.extend_from_slice(text_payload);
                with_text.extend_from_slice(&(text_payload.len() as u32).to_be_bytes());
                with_text.extend_from_slice(&chunk);
                with_text.extend_from_slice(&crc32(&chunk).to_be_bytes());
            }
            with_text.extend_from_slice(&png_bytes[pos..end]);
            pos = end;
        }
        with_text
    }

    /// Minimal little-endian TIFF/EXIF block with one Make=Canon field.
    fn minimal_exif_tiff() -> Vec<u8> {
        let mut tiff = Vec::new();
        tiff.extend_from_slice(b"II");
        tiff.extend_from_slice(&42u16.to_le_bytes());
        tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
        tiff.extend_from_slice(&1u16.to_le_bytes()); // one entry
        tiff.extend_from_slice(&0x010Fu16.to_le_bytes()); // Make
        tiff.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        tiff.extend_from_slice(&6u32.to_le_bytes()); // count
        tiff.extend_from_slice(&26u32.to_le_bytes()); // value offset
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        tiff.extend_from_slice(b"Canon\0");
        tiff
    }

    #[test]
    fn crop_rect_free_percentages_are_exact() {
        let spec = free_crop(25.0, 10.0, 50.0, 40.0);
        assert_eq!(crop_rect(200, 100, &spec).expect("rect"), (50, 10, 100, 40));
    }

    #[test]
    fn crop_rect_aspect_centers_square() {
        let spec = CropSpec {
            mode: CropMode::Aspect,
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            aspect_width: 1.0,
            aspect_height: 1.0,
            anchor: Anchor::Center,
        };
        assert_eq!(crop_rect(200, 100, &spec).expect("rect"), (50, 0, 100, 100));
    }

    #[test]
    fn crop_rect_rejects_out_of_bounds_free_crop() {
        let spec = free_crop(80.0, 0.0, 30.0, 100.0);
        assert!(crop_rect(100, 100, &spec).is_err());
    }

    #[test]
    fn text_font_size_scales_with_short_side() {
        assert_eq!(font_size_px(1000, 5.0), 50.0);
        assert_eq!(font_size_px(10, 1.0), 8.0);
    }

    #[test]
    fn hex_color_parses_and_rejects_bad_values() {
        assert_eq!(
            parse_hex_color(Some("#1a2B3c")).expect("color"),
            [0x1A, 0x2B, 0x3C]
        );
        assert!(parse_hex_color(Some("red")).is_err());
    }

    #[test]
    fn base64_round_trip_plain_and_data_uri() {
        let original = b"omnitools image bytes".to_vec();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&original);
        assert_eq!(decode_base64_text(&encoded).expect("decode"), original);
        let uri = format!("data:image/png;base64,{encoded}");
        assert_eq!(decode_base64_text(&uri).expect("decode uri"), original);
    }

    #[test]
    fn base64_decode_rejects_garbage() {
        assert!(decode_base64_text("not base64!!!").is_err());
        assert!(decode_base64_text("   ").is_err());
    }

    #[test]
    fn strip_jpeg_removes_app1_and_comments_but_keeps_pixels() {
        // SOI + APP0 (JFIF) + APP1 (EXIF) + COM + EOI. The scan is byte-level,
        // so any syntactically valid segment layout works.
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
        jpeg.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x06, b'E', b'x', b'i', b'f']);
        jpeg.extend_from_slice(&[0xFF, 0xFE, 0x00, 0x04, b'h', b'i']);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        let stripped = strip_jpeg(&jpeg).expect("strip");
        assert_eq!(stripped, {
            let mut expected = vec![0xFF, 0xD8];
            expected.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00]);
            expected.extend_from_slice(&[0xFF, 0xD9]);
            expected
        });
    }

    #[test]
    fn strip_png_removes_text_and_time_chunks() {
        let png_bytes = {
            let mut encoder_bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut encoder_bytes, 2, 2);
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                let mut writer = encoder.write_header().expect("header");
                writer.write_image_data(&[255u8; 16]).expect("pixels");
                writer.finish().expect("finish");
            }
            encoder_bytes
        };
        let with_text = png_with_text_chunk();
        let stripped = strip_png(&with_text).expect("strip png");
        assert_eq!(stripped, png_bytes);
    }

    #[test]
    fn strip_webp_drops_exif_and_clears_vp8x_flag() {
        let mut vp8x = vec![0x08 | 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        vp8x[0] = 0x1C; // EXIF + XMP + alpha flags
        let mut chunks = Vec::new();
        chunks.extend_from_slice(b"VP8X");
        chunks.extend_from_slice(&(vp8x.len() as u32).to_le_bytes());
        chunks.extend_from_slice(&vp8x);
        chunks.extend_from_slice(b"EXIF");
        chunks.extend_from_slice(&4u32.to_le_bytes());
        chunks.extend_from_slice(b"data");
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&(4u32 + chunks.len() as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&chunks);
        let stripped = strip_webp(&webp).expect("strip webp");
        assert!(!stripped.windows(4).any(|window| window == b"EXIF"));
        // VP8X flags keep only the alpha bit.
        let flags_position = 12 + 8;
        assert_eq!(stripped[flags_position] & 0x0C, 0);
        assert_eq!(stripped[flags_position] & 0x10, 0x10);
    }

    #[test]
    fn plan_jobs_assigns_unique_names_and_rejects_unsupported_compress() {
        let request = ImageExRequest {
            op: ImageExOp::Compress,
            quality: Some(80),
            crop: None,
            watermark: None,
        };
        let plans = plan_jobs(
            &[PathBuf::from("a/photo.png"), PathBuf::from("b/photo.png")],
            Path::new("out"),
            &request,
        );
        let first = plans[0].as_ref().expect("first");
        let second = plans[1].as_ref().expect("second");
        assert_ne!(first.output_path, second.output_path);
        assert_eq!(
            first.output_path.extension().and_then(|e| e.to_str()),
            Some("png")
        );

        let plans = plan_jobs(&[PathBuf::from("scan.tiff")], Path::new("out"), &request);
        assert!(plans[0].is_err());
    }

    #[test]
    fn compress_png_round_trip_preserves_dimensions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = temp_png(dir.path(), "source.png", 16, 16, [10, 20, 30, 200]);
        let output = dir.path().join("compressed.png");
        let cancel = AtomicBool::new(false);
        let processed = compress(&input, &output, 80, &cancel).expect("compress");
        assert_eq!(processed.format, ImageFormat::Png);
        assert_eq!((processed.width, processed.height), (16, 16));
        let decoded = image::ImageReader::open(&output)
            .expect("open")
            .decode()
            .expect("decode");
        assert_eq!(decoded.dimensions(), (16, 16));
    }

    #[test]
    fn image_watermark_changes_pixels_in_anchor_region() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base_path = temp_png(dir.path(), "base.png", 40, 40, [255, 255, 255, 255]);
        let stamp_path = temp_png(dir.path(), "stamp.png", 10, 10, [255, 0, 0, 255]);
        let output = dir.path().join("watermarked.png");
        let spec = WatermarkSpec {
            kind: WatermarkKind::Image,
            text: None,
            font_size_percent: 5.0,
            color: None,
            opacity: 100.0,
            position: Anchor::TopLeft,
            margin_percent: 0.0,
            image_path: Some(stamp_path.to_string_lossy().to_string()),
            image_scale_percent: 50.0,
        };
        let cancel = AtomicBool::new(false);
        watermark(&base_path, &output, &spec, 85, &cancel).expect("watermark");
        let result = image::ImageReader::open(&output)
            .expect("open")
            .decode()
            .expect("decode")
            .to_rgba8();
        assert_eq!(result.get_pixel(0, 0).0[0..3], [255, 0, 0]);
        assert_eq!(result.get_pixel(39, 39).0[0..3], [255, 255, 255]);
    }

    #[test]
    fn favicon_is_a_multisize_ico() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = temp_png(dir.path(), "logo.png", 128, 96, [0, 128, 255, 255]);
        let output = dir.path().join("logo-favicon.ico");
        let cancel = AtomicBool::new(false);
        let processed = favicon(&input, &output, &cancel).expect("favicon");
        assert_eq!(processed.format, ImageFormat::Ico);
        let file = File::open(&output).expect("open ico");
        let directory = ico::IconDir::read(file).expect("read ico");
        assert!(directory.entries().len() >= 3);
        let sizes: Vec<u32> = directory
            .entries()
            .iter()
            .map(|entry| entry.width())
            .collect();
        assert!(sizes.contains(&16));
        assert!(sizes.contains(&32));
        assert!(sizes.contains(&48));
    }

    #[test]
    fn favicon_tiny_source_keeps_native_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = temp_png(dir.path(), "tiny.png", 10, 10, [255, 0, 0, 255]);
        let output = dir.path().join("tiny-favicon.ico");
        let cancel = AtomicBool::new(false);
        let processed = favicon(&input, &output, &cancel).expect("favicon");
        assert_eq!((processed.width, processed.height), (10, 10));
        let file = File::open(&output).expect("open ico");
        let directory = ico::IconDir::read(file).expect("read ico");
        let sizes: Vec<u32> = directory
            .entries()
            .iter()
            .map(|entry| entry.width())
            .collect();
        assert_eq!(sizes, vec![10]);
    }

    #[test]
    fn favicon_refuses_to_clobber_existing_output() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = temp_png(dir.path(), "logo.png", 32, 32, [0, 128, 255, 255]);
        let output = dir.path().join("logo-favicon.ico");
        let cancel = AtomicBool::new(false);
        favicon(&input, &output, &cancel).expect("first favicon");
        let error = favicon(&input, &output, &cancel).expect_err("second favicon");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(
            error.message.contains("already exists"),
            "unexpected message: {}",
            error.message
        );
    }

    #[test]
    fn inspect_png_reports_real_text_entries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tagged.png");
        std::fs::write(&path, png_with_text_chunk()).expect("write png");
        let report = inspect_one(&path);
        assert!(report.error.is_none(), "report error: {:?}", report.error);
        assert!(report.strippable);
        assert!(
            report
                .entries
                .iter()
                .any(|entry| entry.key.contains("Comment") && entry.value == "hello"),
            "entries: {:?}",
            report.entries
        );
    }

    #[test]
    fn webp_exif_collection_tolerates_exif_prefix() {
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend_from_slice(&minimal_exif_tiff());
        let mut chunks = Vec::new();
        chunks.extend_from_slice(b"EXIF");
        chunks.extend_from_slice(&(exif.len() as u32).to_le_bytes());
        chunks.extend_from_slice(&exif);
        if exif.len() % 2 == 1 {
            chunks.push(0);
        }
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&(4u32 + chunks.len() as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&chunks);

        let mut entries = Vec::new();
        collect_webp_metadata(&webp, &mut entries);
        assert!(
            entries
                .iter()
                .any(|entry| entry.key == "Manufacturer" || entry.key == "Make"),
            "entries: {entries:?}"
        );
        assert!(
            entries.iter().any(|entry| entry.value.contains("Canon")),
            "entries: {entries:?}"
        );
        assert!(
            !entries
                .iter()
                .any(|entry| entry.value.contains("could not be parsed")),
            "EXIF prefix must be stripped before parsing"
        );
    }

    #[test]
    fn base64_file_encode_and_decode_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let input = temp_png(dir.path(), "source.png", 4, 3, [12, 34, 56, 255]);
        let encoded = dir.path().join("source.data-uri.txt");
        let decoded = dir.path().join("restored.png");
        let cancel = AtomicBool::new(false);

        let processed = base64_encode_file(&input, &encoded, &cancel).expect("encode");
        assert_eq!(processed.format, ImageFormat::Png);
        let text = std::fs::read_to_string(&encoded).expect("read text");
        assert!(text.starts_with("data:image/png;base64,"));

        let processed = base64_decode_file(&encoded, &decoded, &cancel).expect("decode");
        assert_eq!((processed.width, processed.height), (4, 3));
        assert_eq!(
            std::fs::read(&decoded).expect("decoded bytes"),
            std::fs::read(&input).expect("input bytes")
        );
    }

    #[test]
    fn strip_metadata_honours_cancel_flag() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("tagged.png");
        std::fs::write(&path, png_with_text_chunk()).expect("write png");
        let cancel = AtomicBool::new(true);
        let error =
            strip_metadata_file(&path, &dir.path().join("out.png"), &cancel).expect_err("canceled");
        assert_eq!(error.code, AppErrorCode::Canceled);
    }
}
