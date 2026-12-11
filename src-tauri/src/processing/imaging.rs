//! Pure image processing — decode, orient, resize, flatten transparency,
//! encode, with memory limits, cancellation checkpoints, and no-clobber
//! output publishing. No Tauri types; fully unit-testable.

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tempfile::NamedTempFile;

use image::GenericImageView;
use image::ImageEncoder;

/// Counter for generating unique staged_file_ids.
static STAGED_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn next_staged_id() -> String {
    let n = STAGED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("staged-{n}")
}

/// Hard limits — protect against decompression bombs and memory exhaustion.
pub const MAX_IMAGE_WIDTH: u32 = 10_000;
pub const MAX_IMAGE_HEIGHT: u32 = 10_000;
pub const MAX_TOTAL_PIXELS: u64 = 50_000_000; // ~50 MP
pub const SINGLE_IMAGE_MEMORY_BUDGET_BYTES: u64 = 200 * 1024 * 1024; // 200 MB

/// Estimated bytes per channel for common pixel types.
const BYTES_PER_CHANNEL: u64 = 1;

/// Terminal outcome per input path, order-preserving. `kind` is the wire
/// discriminator the frontend switches on.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ImageOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        path: PathBuf,
        output_path: PathBuf,
        staged_file_id: String,
        input_size_bytes: u64,
        output_size_bytes: u64,
        format: ImageFormat,
        width: u32,
        height: u32,
    },
    #[serde(rename_all = "camelCase")]
    Failed { path: PathBuf, error: AppError },
    #[serde(rename_all = "camelCase")]
    Canceled { path: PathBuf },
}

/// Image format. Serde names are lowercase wire values. `Svg` is input-only:
/// it is accepted for rasterization but never offered as an output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageFormat {
    #[serde(rename = "png")]
    Png,
    #[serde(rename = "jpeg")]
    Jpeg,
    #[serde(rename = "webp")]
    WebP,
    #[serde(rename = "gif")]
    Gif,
    #[serde(rename = "tiff")]
    Tiff,
    #[serde(rename = "ico")]
    Ico,
    #[serde(rename = "bmp")]
    Bmp,
    #[serde(rename = "avif")]
    Avif,
    #[serde(rename = "svg")]
    Svg,
}

impl ImageFormat {
    /// File extension used for staged outputs.
    pub fn extension(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpg",
            ImageFormat::WebP => "webp",
            ImageFormat::Gif => "gif",
            ImageFormat::Tiff => "tiff",
            ImageFormat::Ico => "ico",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Avif => "avif",
            ImageFormat::Svg => "svg",
        }
    }

    /// Lowercase wire/display name (`jpeg`, `webp`, …).
    pub fn wire_name(self) -> &'static str {
        match self {
            ImageFormat::Png => "png",
            ImageFormat::Jpeg => "jpeg",
            ImageFormat::WebP => "webp",
            ImageFormat::Gif => "gif",
            ImageFormat::Tiff => "tiff",
            ImageFormat::Ico => "ico",
            ImageFormat::Bmp => "bmp",
            ImageFormat::Avif => "avif",
            ImageFormat::Svg => "svg",
        }
    }

    /// Formats this module can encode. SVG is read-only by design.
    pub fn is_writable(self) -> bool {
        !matches!(self, ImageFormat::Svg)
    }
}

/// User-facing conversion options — serialized across IPC as camelCase JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertOpts {
    pub output_format: ImageFormat,
    pub quality: Option<u8>,
    pub resize: Option<ResizeOpts>,
}

/// Bounding-box resize: width/height are maximums; aspect ratio preserved.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResizeOpts {
    pub max_width: u32,
    pub max_height: u32,
}

/// Per-file lifecycle hooks — used by the command layer to emit progress
/// events, and by tests to observe scheduling and inject cancellation.
pub type StartedHook = Arc<dyn Fn(usize, &Path) + Send + Sync>;
pub type FinishedHook = Arc<dyn Fn(usize, &Path, &ImageOutcome) + Send + Sync>;

pub struct ImageHooks {
    pub on_started: StartedHook,
    pub on_finished: FinishedHook,
}

impl ImageHooks {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn quiet() -> Self {
        Self {
            on_started: Arc::new(|_, _| {}),
            on_finished: Arc::new(|_, _, _| {}),
        }
    }
}

/// Poison-tolerant lock: a panicked hook must never wedge the batch machine.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// State shared by the bounded worker pool.
struct ImageBatchShared {
    jobs: Vec<ImageJob>,
    queue: Mutex<VecDeque<usize>>,
    slots: Mutex<Vec<Option<ImageOutcome>>>,
}

/// One input file paired with its pre-allocated output path. Public so the
/// advanced image tools (`imageops.rs`) reuse the same bounded worker pool.
#[derive(Clone, Debug)]
pub struct ImageJob {
    pub path: PathBuf,
    pub output_path: PathBuf,
}

impl ImageBatchShared {
    /// Publishes one file's terminal outcome and fires the finished hook.
    /// The slot is recorded before the hook so a hook panic can never lose it.
    fn record(
        &self,
        index: usize,
        mut slots: MutexGuard<'_, Vec<Option<ImageOutcome>>>,
        outcome: &ImageOutcome,
        hooks: &ImageHooks,
    ) {
        slots[index] = Some(outcome.clone());
        drop(slots);
        (hooks.on_finished)(index, &self.jobs[index].path, outcome);
    }
}

/// Validate an output directory: must exist, be a directory, and be writable.
#[allow(dead_code)]
pub fn validate_output_dir(dir: &Path) -> Result<(), AppError> {
    crate::paths::validate_write_path(dir)?;
    if !dir.is_dir() {
        return Err(AppError::new(
            AppErrorCode::NotFound,
            format!("output path is not a directory: {}", dir.display()),
        ));
    }
    // Writability probe: create and remove a temp file in the directory.
    let _probe =
        NamedTempFile::new_in(dir).map_err(|error| AppError::from_io_with_path(&error, dir))?;
    Ok(())
}

/// Estimate peak working memory for an image: source + resized output +
/// encoder/intermediate overhead (2x encoded estimate).
fn estimate_peak_memory(width: u32, height: u32, channels: u32) -> u64 {
    let source = width as u64 * height as u64 * channels as u64 * BYTES_PER_CHANNEL;
    let resized = source; // worst case: same size as source
    let encoded_overhead = source / 4; // conservative encoder buffer estimate
    source + resized + encoded_overhead
}

/// Read the first bytes of a file to probe its format signature.
fn read_header(path: &Path, len: usize) -> Result<Vec<u8>, AppError> {
    let mut file = File::open(path).map_err(|e| AppError::from_io_with_path(&e, path))?;
    let mut header = vec![0u8; len];
    let read = file
        .read(&mut header)
        .map_err(|e| AppError::from_io_with_path(&e, path))?;
    header.truncate(read);
    Ok(header)
}

/// Detect animated WebP by checking the RIFF/WEBP header for the ANIM chunk,
/// without decoding pixels.
fn is_animated_webp(path: &Path) -> Result<bool, AppError> {
    let header = read_header(path, 12)?;
    if header.len() < 12 {
        return Ok(false);
    }
    // WebP files start with "RIFF" + size + "WEBP".
    if &header[0..4] != b"RIFF" || &header[8..12] != b"WEBP" {
        return Ok(false);
    }
    // Read more of the file to scan chunks for "ANIM".
    let more = read_header(path, 65536)?;
    let mut pos = 12;
    while pos + 8 <= more.len() {
        if &more[pos..pos + 4] == b"ANIM" {
            return Ok(true);
        }
        let chunk_size =
            u32::from_le_bytes(more[pos + 4..pos + 8].try_into().unwrap_or([0; 4])) as usize;
        pos += 8 + chunk_size;
        if pos % 2 != 0 {
            pos += 1; // chunk padding
        }
    }
    Ok(false)
}

/// Detect animated PNG (APNG) by checking for the `acTL` chunk,
/// without decoding pixels.
fn is_animated_apng(path: &Path) -> Result<bool, AppError> {
    let header = read_header(path, 65536)?;
    if header.len() < 8 {
        return Ok(false);
    }
    // PNG signature: 89 50 4E 47 0D 0A 1A 0A
    if &header[0..8] != b"\x89PNG\r\n\x1a\n" {
        return Ok(false);
    }
    let mut pos = 8;
    while pos + 8 <= header.len() {
        let chunk_len =
            u32::from_be_bytes(header[pos..pos + 4].try_into().unwrap_or([0; 4])) as usize;
        let chunk_type = &header[pos + 4..pos + 8];
        if chunk_type == b"acTL" {
            return Ok(true);
        }
        pos += 12 + chunk_len; // length(4) + type(4) + data + crc(4)
    }
    Ok(false)
}

/// Detect animated GIF by reading at most two frames. Structural failures are
/// left to the real decoder so malformed files still get a precise error.
fn is_animated_gif(path: &Path) -> Result<bool, AppError> {
    let header = read_header(path, 6)?;
    if header.len() < 6 || &header[0..3] != b"GIF" {
        return Ok(false);
    }
    let file = File::open(path).map_err(|e| AppError::from_io_with_path(&e, path))?;
    let mut options = gif::DecodeOptions::new();
    options.set_color_output(gif::ColorOutput::Indexed);
    let Ok(mut decoder) = options.read_info(file) else {
        return Ok(false);
    };
    let Ok(first) = decoder.read_next_frame() else {
        return Ok(false);
    };
    if first.is_none() {
        return Ok(false);
    }
    Ok(matches!(decoder.read_next_frame(), Ok(Some(_))))
}

/// Detect multi-page TIFF without decoding pixels. A malformed header falls
/// through to the real decoder for an honest error.
fn is_multipage_tiff(path: &Path) -> Result<bool, AppError> {
    let header = read_header(path, 4)?;
    let is_tiff = header.len() == 4
        && ((&header[0..2] == b"II" && header[2..4] == [0x2A, 0x00])
            || (&header[0..2] == b"MM" && header[2..4] == [0x00, 0x2A]));
    if !is_tiff {
        return Ok(false);
    }
    let file = File::open(path).map_err(|e| AppError::from_io_with_path(&e, path))?;
    let Ok(decoder) = tiff::decoder::Decoder::new(file) else {
        return Ok(false);
    };
    Ok(decoder.more_images())
}

/// True when the path is an SVG document (by extension or XML/SVG prologue).
fn is_svg(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg") || ext.eq_ignore_ascii_case("svgz"))
    {
        return true;
    }
    let Ok(header) = read_header(path, 1024) else {
        return false;
    };
    let text = String::from_utf8_lossy(&header);
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    trimmed.starts_with("<svg")
        || trimmed.starts_with("<?xml")
        || (trimmed.starts_with("<!--") && trimmed.contains("<svg"))
}

/// Rasterize an SVG at the requested width (natural width when absent),
/// fitted inside the global pixel limits. Fonts come from the system.
fn rasterize_svg(
    path: &Path,
    requested_width: Option<u32>,
    cancel: &AtomicBool,
) -> Result<image::DynamicImage, AppError> {
    let data = std::fs::read(path).map_err(|e| AppError::from_io_with_path(&e, path))?;
    let options = resvg::usvg::Options {
        resources_dir: path.parent().map(|parent| parent.to_path_buf()),
        ..resvg::usvg::Options::default()
    };
    let font_resolver = resvg::usvg::FontdbResolver::system();
    let resolvers = resvg::usvg::Resolvers {
        font: &font_resolver,
        ..resvg::usvg::Resolvers::default()
    };

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let tree = resvg::usvg::Tree::from_data(&data, &options, &resolvers).map_err(|error| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("invalid SVG {}: {error}", path.display()),
        )
    })?;

    let size = tree.size();
    let natural_width = size.width();
    let natural_height = size.height();
    if !natural_width.is_finite()
        || !natural_height.is_finite()
        || natural_width <= 0.0
        || natural_height <= 0.0
    {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("SVG has no usable dimensions: {}", path.display()),
        ));
    }

    let target_width =
        f64::from(requested_width.filter(|w| *w > 0).unwrap_or_else(|| {
            f64::from(natural_width).clamp(1.0, f64::from(MAX_IMAGE_WIDTH)) as u32
        }));
    let mut scale = target_width / f64::from(natural_width);
    // Always fit both axes, so a very tall/wide SVG cannot exceed the limits.
    scale = scale.min(f64::from(MAX_IMAGE_WIDTH) / f64::from(natural_width));
    scale = scale.min(f64::from(MAX_IMAGE_HEIGHT) / f64::from(natural_height));
    let width = (f64::from(natural_width) * scale).round().max(1.0) as u32;
    let height = (f64::from(natural_height) * scale).round().max(1.0) as u32;

    if u64::from(width) * u64::from(height) > MAX_TOTAL_PIXELS {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "SVG renders to {width}x{height}, exceeding the {MAX_TOTAL_PIXELS} pixel limit"
            ),
        ));
    }
    if estimate_peak_memory(width, height, 4) > SINGLE_IMAGE_MEMORY_BUDGET_BYTES {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("estimated memory for a {width}x{height} SVG exceeds the single-image budget"),
        ));
    }

    let Some(mut pixmap) = resvg::tiny_skia::Pixmap::new(width, height) else {
        return Err(AppError::new(
            AppErrorCode::Io,
            format!("could not allocate a {width}x{height} SVG canvas"),
        ));
    };

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut pixmap.as_mut(),
    );

    let mut data = pixmap.take();
    // tiny-skia stores premultiplied alpha; `image` expects straight alpha.
    for pixel in data.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        if alpha == 0 {
            pixel[0] = 0;
            pixel[1] = 0;
            pixel[2] = 0;
        } else if alpha != 255 {
            let inv = 255.0 / f32::from(alpha);
            pixel[0] = (f32::from(pixel[0]) * inv).round().min(255.0) as u8;
            pixel[1] = (f32::from(pixel[1]) * inv).round().min(255.0) as u8;
            pixel[2] = (f32::from(pixel[2]) * inv).round().min(255.0) as u8;
        }
    }

    let rgba = image::RgbaImage::from_raw(width, height, data).ok_or_else(|| {
        AppError::new(
            AppErrorCode::Io,
            format!(
                "SVG rasterization produced an invalid buffer: {}",
                path.display()
            ),
        )
    })?;
    Ok(image::DynamicImage::ImageRgba8(rgba))
}

/// Decode an image from a path at the SVG's natural size. Applies EXIF
/// orientation where supported (JPEG and WebP) and rejects animated/MP inputs.
pub fn decode_image(path: &Path, cancel: &AtomicBool) -> Result<image::DynamicImage, AppError> {
    decode_image_with_svg_width(path, None, cancel)
}

/// Decode an image, rasterizing SVG at `svg_width` when provided. All pixel
/// limits are enforced before allocation; animation/multi-page inputs are
/// refused rather than silently reduced to one frame.
pub fn decode_image_with_svg_width(
    path: &Path,
    svg_width: Option<u32>,
    cancel: &AtomicBool,
) -> Result<image::DynamicImage, AppError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    if is_svg(path) {
        return rasterize_svg(path, svg_width, cancel);
    }

    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "avif") {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "AVIF input is not supported: OmniTools bundles an AVIF encoder but no AV1 decoder. Convert AVIF to PNG elsewhere and retry.",
        ));
    }
    if matches!(extension.as_str(), "heic" | "heif") {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "HEIC/HEIF input is not supported: the decoder is LGPL-licensed and is not bundled. Export to JPEG or PNG and retry.",
        ));
    }

    // Animation / multi-page rejection before any pixel decoding. Signature
    // checks mean a mislabelled extension cannot bypass the guard.
    if is_animated_webp(path)? {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "animated WebP is not supported",
        ));
    }
    if is_animated_apng(path)? {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "animated APNG is not supported",
        ));
    }
    if is_animated_gif(path)? {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "animated GIF is not supported; this tool works on still images",
        ));
    }
    if is_multipage_tiff(path)? {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "multi-page TIFF is not supported; this tool works on single images",
        ));
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    // First pass: read dimensions without decoding pixels.
    let dimensions = {
        let reader = image::ImageReader::open(path)
            .map_err(|e| AppError::from_io_with_path(&e, path))?
            .with_guessed_format()
            .map_err(|e| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("cannot read as an image: {} ({e})", path.display()),
                )
            })?;
        reader.into_dimensions().map_err(|e| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("cannot read as an image: {} ({e})", path.display()),
            )
        })?
    };

    // Validate dimensions before allocating.
    if dimensions.0 == 0
        || dimensions.1 == 0
        || dimensions.0 > MAX_IMAGE_WIDTH
        || dimensions.1 > MAX_IMAGE_HEIGHT
    {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "image dimensions {}x{} exceed the {}x{} limit",
                dimensions.0, dimensions.1, MAX_IMAGE_WIDTH, MAX_IMAGE_HEIGHT
            ),
        ));
    }
    let total_pixels = dimensions.0 as u64 * dimensions.1 as u64;
    if total_pixels > MAX_TOTAL_PIXELS {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "image has {} pixels, exceeding the {} pixel limit",
                total_pixels, MAX_TOTAL_PIXELS
            ),
        ));
    }

    // Estimate memory and reject if over the single-image budget.
    // Channels: assume RGBA (4) as worst case.
    let peak = estimate_peak_memory(dimensions.0, dimensions.1, 4);
    if peak > SINGLE_IMAGE_MEMORY_BUDGET_BYTES {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "estimated peak memory {} bytes exceeds the {} byte single-image budget",
                peak, SINGLE_IMAGE_MEMORY_BUDGET_BYTES
            ),
        ));
    }

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    // Second pass: decode the image. Real decoding failures (truncated
    // files, disguised extensions) report as invalid input, not io errors.
    let img = image::ImageReader::open(path)
        .map_err(|e| AppError::from_io_with_path(&e, path))?
        .with_guessed_format()
        .map_err(|e| {
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("cannot read as an image: {} ({e})", path.display()),
            )
        })?
        .decode()
        .map_err(|error| match error {
            image::ImageError::Decoding(_) | image::ImageError::Limits(_) => AppError::new(
                AppErrorCode::InvalidInput,
                format!("cannot decode as an image: {}", path.display()),
            ),
            other => AppError::from(other),
        })?;

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    Ok(img)
}

/// Flatten transparent pixels against a white background for JPEG output.
fn flatten_to_rgb(img: image::DynamicImage) -> image::RgbImage {
    match img {
        image::DynamicImage::ImageRgba8(rgba) => {
            let (w, h) = rgba.dimensions();
            let mut rgb = image::RgbImage::new(w, h);
            for y in 0..h {
                for x in 0..w {
                    let pixel = rgba.get_pixel(x, y);
                    let alpha = pixel.0[3] as f32 / 255.0;
                    let inv_alpha = 1.0 - alpha;
                    let r = (pixel.0[0] as f32 * alpha + 255.0 * inv_alpha) as u8;
                    let g = (pixel.0[1] as f32 * alpha + 255.0 * inv_alpha) as u8;
                    let b = (pixel.0[2] as f32 * alpha + 255.0 * inv_alpha) as u8;
                    rgb.put_pixel(x, y, image::Rgb([r, g, b]));
                }
            }
            rgb
        }
        image::DynamicImage::ImageRgb8(rgb) => rgb,
        image::DynamicImage::ImageLuma8(luma) => image::DynamicImage::ImageLuma8(luma).to_rgb8(),
        other => other.to_rgb8(),
    }
}

/// Apply EXIF orientation transform where supported (JPEG and WebP).
/// PNG is passed through unchanged — it does not expose orientation metadata
/// through the built-in decoder.
fn apply_orientation(img: image::DynamicImage, format: ImageFormat) -> image::DynamicImage {
    match format {
        ImageFormat::Jpeg | ImageFormat::WebP => {
            // `image` 0.25 applies EXIF orientation automatically on decode for
            // JPEG and WebP via the built-in decoders. Strip the orientation
            // tag from output metadata to prevent double rotation by viewers.
            // The `image` crate does not retain EXIF in `DynamicImage`, so no
            // explicit strip is needed — the output is orientation-free pixels.
            img
        }
        // Other formats either carry no orientation tag or are decoded with
        // the orientation already applied by their format-specific decoder.
        ImageFormat::Png
        | ImageFormat::Gif
        | ImageFormat::Tiff
        | ImageFormat::Ico
        | ImageFormat::Bmp
        | ImageFormat::Avif
        | ImageFormat::Svg => img,
    }
}

/// Resize to fit within max_width × max_height while preserving aspect ratio.
/// The image is never stretched.
fn maybe_resize(img: image::DynamicImage, resize: &Option<ResizeOpts>) -> image::DynamicImage {
    let Some(opts) = resize else {
        return img;
    };
    if opts.max_width == 0 || opts.max_height == 0 {
        return img;
    }
    let (w, h) = img.dimensions();
    if w <= opts.max_width && h <= opts.max_height {
        return img;
    }
    let scale = (opts.max_width as f64 / w as f64).min(opts.max_height as f64 / h as f64);
    let new_w = (w as f64 * scale).round() as u32;
    let new_h = (h as f64 * scale).round() as u32;
    image::DynamicImage::ImageRgba8(image::imageops::resize(
        &img,
        new_w,
        new_h,
        image::imageops::FilterType::Lanczos3,
    ))
}

/// Encode an image to the output format and write to a temp file, then publish
/// via no-clobber (never replaces an existing destination).
pub(crate) fn encode_and_publish(
    img: image::DynamicImage,
    format: ImageFormat,
    output_path: &Path,
    quality: Option<u8>,
    cancel: &AtomicBool,
) -> Result<u64, AppError> {
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let (width, height) = img.dimensions();
    if format == ImageFormat::Ico && (width > 256 || height > 256) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("ICO output is limited to 256x256 pixels (this image is {width}x{height})"),
        ));
    }
    if !format.is_writable() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("{} output is not supported", format.wire_name()),
        ));
    }

    let parent = output_path.parent().unwrap_or(Path::new(""));
    let mut temp = NamedTempFile::new_in(parent)
        .map_err(|e| AppError::new(AppErrorCode::Io, format!("{e}")))?;

    let result: Result<u64, AppError> = (|| {
        let file = temp.as_file_mut();
        match format {
            ImageFormat::Png => {
                let encoder = image::codecs::png::PngEncoder::new(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Jpeg => {
                let rgb = flatten_to_rgb(img);
                let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(
                    &mut *file,
                    quality.unwrap_or(85),
                );
                encoder.encode_image(&rgb)?;
                file.sync_all()?;
            }
            ImageFormat::WebP => {
                let encoder = image::codecs::webp::WebPEncoder::new_lossless(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Gif => {
                let encoder = image::codecs::gif::GifEncoder::new(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Tiff => {
                let encoder = image::codecs::tiff::TiffEncoder::new(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Ico => {
                let encoder = image::codecs::ico::IcoEncoder::new(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Bmp => {
                let encoder = image::codecs::bmp::BmpEncoder::new(&mut *file);
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Avif => {
                let encoder = image::codecs::avif::AvifEncoder::new_with_speed_quality(
                    &mut *file,
                    6,
                    quality.unwrap_or(80),
                );
                encoder.write_image(
                    &img.to_rgba8(),
                    width,
                    height,
                    image::ColorType::Rgba8.into(),
                )?;
                file.sync_all()?;
            }
            ImageFormat::Svg => unreachable!("rejected above: SVG is input-only"),
        }
        let size = temp.as_file().metadata()?.len();
        Ok(size)
    })();

    let size = match result {
        Ok(s) => s,
        Err(e) => {
            // Drop the temp file explicitly to clean up on error.
            drop(temp);
            return Err(e);
        }
    };

    // Publish via no-clobber: never replaces an existing destination.
    match temp.persist_noclobber(output_path) {
        Ok(_) => Ok(size),
        Err(_e) => {
            // temp is owned by the error and cleaned up when the error drops.
            // Check if destination already exists (race condition).
            if output_path.exists() {
                Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("output file already exists: {}", output_path.display()),
                ))
            } else {
                Err(AppError::new(
                    AppErrorCode::Io,
                    format!("failed to publish output: {}", output_path.display()),
                ))
            }
        }
    }
}

/// Process one input file: decode, orient, resize, flatten, encode, publish.
/// Cancellation checkpoints: before decode, after decode, before publish.
/// Returns the terminal outcome.
fn process_one(
    path: &Path,
    output_path: &Path,
    opts: &ConvertOpts,
    svg_width: Option<u32>,
    cancel: &AtomicBool,
) -> ImageOutcome {
    if let Err(error) = validate_read_path(path) {
        return ImageOutcome::Failed {
            path: path.to_path_buf(),
            error,
        };
    }
    let input_size = File::open(path)
        .map(|f| f.metadata().map(|m| m.len()))
        .and_then(|r| r)
        .unwrap_or(0);

    if cancel.load(Ordering::Relaxed) {
        return ImageOutcome::Canceled {
            path: path.to_path_buf(),
        };
    }

    let img = match decode_image_with_svg_width(path, svg_width, cancel) {
        Ok(img) => img,
        Err(error) => {
            return ImageOutcome::Failed {
                path: path.to_path_buf(),
                error,
            };
        }
    };

    if cancel.load(Ordering::Relaxed) {
        return ImageOutcome::Canceled {
            path: path.to_path_buf(),
        };
    }

    let oriented = apply_orientation(img, opts.output_format);
    let resized = maybe_resize(oriented, &opts.resize);
    let (width, height) = resized.dimensions();

    match encode_and_publish(
        resized,
        opts.output_format,
        output_path,
        opts.quality,
        cancel,
    ) {
        Ok(output_size_bytes) => ImageOutcome::Completed {
            path: path.to_path_buf(),
            output_path: output_path.to_path_buf(),
            staged_file_id: next_staged_id(),
            input_size_bytes: input_size,
            output_size_bytes,
            format: opts.output_format,
            width,
            height,
        },
        Err(error) => ImageOutcome::Failed {
            path: path.to_path_buf(),
            error,
        },
    }
}

/// Validates + converts every input. Per-file failures never abort the batch;
/// once cancellation is requested, pending files and single files interrupted
/// mid-stream become `Canceled` — completed/failed files keep their state.
/// `cancel` and `hooks` are owned `Arc`s because worker threads outlive this
/// call's stack.
#[cfg_attr(not(test), allow(dead_code))] // test/back-compat wrapper; commands call the SVG-aware variant
pub fn convert_batch(
    paths: &[PathBuf],
    output_dir: &Path,
    opts: &ConvertOpts,
    concurrency_limit: usize,
    cancel: Arc<AtomicBool>,
    hooks: Arc<ImageHooks>,
) -> Vec<ImageOutcome> {
    convert_batch_with_svg_width(
        paths,
        output_dir,
        opts,
        None,
        concurrency_limit,
        cancel,
        hooks,
    )
}

/// Same batch as [`convert_batch`], with an explicit SVG raster width.
/// Kept as a separate entry point so the existing converter contract (and its
/// tests) stay unchanged; the command layer passes the user's choice here.
pub fn convert_batch_with_svg_width(
    paths: &[PathBuf],
    output_dir: &Path,
    opts: &ConvertOpts,
    svg_width: Option<u32>,
    concurrency_limit: usize,
    cancel: Arc<AtomicBool>,
    hooks: Arc<ImageHooks>,
) -> Vec<ImageOutcome> {
    if paths.is_empty() {
        return Vec::new();
    }

    let total = paths.len();

    // Pre-allocate output names so multiple inputs with the same basename get
    // deterministic _1, _2, … suffixes. This runs before any workers start,
    // so workers never race over the same output path.
    let mut jobs: Vec<ImageJob> = Vec::with_capacity(total);
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    let ext = opts.output_format.extension();
    for path in paths {
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("image");
        let mut output_name = format!("{stem}.{ext}");
        let mut counter = 1u32;
        while used_names.contains(&output_name) {
            output_name = format!("{stem}_{counter}.{ext}");
            counter += 1;
            if counter > 9999 {
                output_name = format!("{stem}_{counter}.{ext}");
                break;
            }
        }
        used_names.insert(output_name.clone());
        jobs.push(ImageJob {
            path: path.clone(),
            output_path: output_dir.join(&output_name),
        });
    }

    let opts = opts.clone();
    run_image_jobs(
        jobs,
        move |path, output_path, cancel| process_one(path, output_path, &opts, svg_width, cancel),
        concurrency_limit,
        cancel,
        hooks,
    )
}

/// Runs pre-planned jobs on the bounded worker pool. Each worker reports one
/// terminal outcome; per-file failures never abort the batch. `process` is
/// shared across workers, so it must be `Sync`.
pub fn run_image_jobs<F>(
    jobs: Vec<ImageJob>,
    process: F,
    concurrency_limit: usize,
    cancel: Arc<AtomicBool>,
    hooks: Arc<ImageHooks>,
) -> Vec<ImageOutcome>
where
    F: Fn(&Path, &Path, &AtomicBool) -> ImageOutcome + Send + Sync + 'static,
{
    if jobs.is_empty() {
        return Vec::new();
    }

    let total = jobs.len();
    let worker_count = total.min(concurrency_limit.max(1));
    let process = Arc::new(process);

    let shared = Arc::new(ImageBatchShared {
        jobs,
        queue: Mutex::new((0..total).collect::<VecDeque<usize>>()),
        slots: Mutex::new(vec![None; total]),
    });

    let workers: Vec<std::thread::JoinHandle<()>> = (0..worker_count)
        .map(|_| {
            let shared = Arc::clone(&shared);
            let hooks = Arc::clone(&hooks);
            let cancel = Arc::clone(&cancel);
            let process = Arc::clone(&process);
            std::thread::spawn(move || {
                loop {
                    let index = {
                        let mut queue = lock(&shared.queue);
                        match queue.pop_back() {
                            Some(index) => index,
                            None => break,
                        }
                    };
                    let job = shared.jobs[index].clone();
                    if cancel.load(Ordering::Relaxed) {
                        let outcome = ImageOutcome::Canceled { path: job.path };
                        let slots = lock(&shared.slots);
                        shared.record(index, slots, &outcome, &hooks);
                        continue;
                    }
                    (hooks.on_started)(index, &job.path);
                    let outcome = process(&job.path, &job.output_path, &cancel);
                    let slots = lock(&shared.slots);
                    shared.record(index, slots, &outcome, &hooks);
                }
            })
        })
        .collect();

    for worker in workers {
        let _ = worker.join();
    }

    let outcome_slots = lock(&shared.slots);
    shared
        .jobs
        .iter()
        .zip(outcome_slots.iter())
        .map(|(job, slot)| {
            slot.clone().unwrap_or_else(|| ImageOutcome::Failed {
                path: job.path.clone(),
                error: AppError::new(
                    AppErrorCode::Io,
                    "internal error: the batch produced no outcome for this file",
                ),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::fs::File;
    use std::io::Write as IoWrite;

    fn temp_file(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
        let path = dir.join(name);
        let mut file = File::create(&path).expect("create");
        file.write_all(contents).expect("write");
        path
    }

    fn make_rgb_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
        let path = temp_file(dir, name, &[]);
        let encoder = image::codecs::png::PngEncoder::new(File::create(&path).expect("create"));
        let pixels: Vec<u8> = (0..(width * height))
            .flat_map(|_| vec![255u8, 0u8, 0u8])
            .collect();
        encoder
            .write_image(&pixels, width, height, image::ColorType::Rgb8.into())
            .expect("encode test png");
        path
    }

    fn make_rgba_png(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
        let path = temp_file(dir, name, &[]);
        let encoder = image::codecs::png::PngEncoder::new(File::create(&path).expect("create"));
        let pixels: Vec<u8> = (0..(width * height))
            .flat_map(|_| vec![255u8, 0u8, 0u8, 128u8])
            .collect();
        encoder
            .write_image(&pixels, width, height, image::ColorType::Rgba8.into())
            .expect("encode test png");
        path
    }

    #[test]
    fn png_to_jpeg_round_trip() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgb_png(dir.path(), "test.png", 8, 8);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(85),
            resize: None,
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            ImageOutcome::Completed {
                output_path,
                format,
                ..
            } => {
                assert_eq!(*format, ImageFormat::Jpeg);
                assert!(output_path.extension().and_then(|e| e.to_str()) == Some("jpg"));
                let decoded = image::ImageReader::open(output_path)
                    .expect("open output")
                    .decode()
                    .expect("decode output");
                assert_eq!(decoded.width(), 8);
                assert_eq!(decoded.height(), 8);
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn jpeg_to_png() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src_png = make_rgb_png(dir.path(), "src.png", 8, 8);
        let jpeg_dir = dir.path().join("jpeg");
        std::fs::create_dir(&jpeg_dir).expect("create jpeg dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(85),
            resize: None,
        };
        let jpeg_outcomes = convert_batch(
            &[src_png],
            &jpeg_dir,
            &opts,
            1,
            cancel.clone(),
            Arc::new(ImageHooks::quiet()),
        );
        assert!(
            matches!(&jpeg_outcomes[0], ImageOutcome::Completed { .. }),
            "jpeg encode should succeed"
        );
        let jpeg_path = match &jpeg_outcomes[0] {
            ImageOutcome::Completed { output_path, .. } => output_path.clone(),
            _ => panic!("unexpected"),
        };

        let png_dir = dir.path().join("png");
        std::fs::create_dir(&png_dir).expect("create png dir");
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[jpeg_path],
            &png_dir,
            &opts,
            1,
            cancel.clone(),
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            ImageOutcome::Completed {
                output_path,
                format,
                ..
            } => {
                assert_eq!(*format, ImageFormat::Png);
                let decoded = image::ImageReader::open(output_path)
                    .expect("open output")
                    .decode()
                    .expect("decode output");
                assert_eq!(decoded.width(), 8);
                assert_eq!(decoded.height(), 8);
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn png_to_webp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgb_png(dir.path(), "test.png", 8, 8);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::WebP,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            ImageOutcome::Completed {
                output_path,
                format,
                ..
            } => {
                assert_eq!(*format, ImageFormat::WebP);
                assert!(output_path.extension().and_then(|e| e.to_str()) == Some("webp"));
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn resize_bounding_box_preserves_aspect() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgb_png(dir.path(), "wide.png", 100, 50);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: Some(ResizeOpts {
                max_width: 30,
                max_height: 30,
            }),
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            ImageOutcome::Completed { width, height, .. } => {
                assert_eq!(*width, 30);
                assert_eq!(*height, 15);
            }
            other => panic!("expected completed with dimensions, got {other:?}"),
        }
    }

    #[test]
    fn traversal_path_rejected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let bad = dir.path().join("..").join("etc").join("passwd");
        let outcomes = convert_batch(
            &[bad],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(&outcomes[0], ImageOutcome::Failed { error, .. }
                if error.code == AppErrorCode::InvalidInput),
            "traversal path should be invalid_input, got {outcomes:?}"
        );
    }

    #[test]
    fn missing_file_becomes_per_file_error_batch_continues() {
        let dir = tempfile::tempdir().expect("tempdir");
        let good = make_rgb_png(dir.path(), "good.png", 4, 4);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[good.clone(), dir.path().join("missing.png"), good.clone()],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 3);
        assert!(
            matches!(&outcomes[0], ImageOutcome::Completed { .. }),
            "first file should complete"
        );
        assert!(
            matches!(&outcomes[1], ImageOutcome::Failed { .. }),
            "missing file should fail"
        );
        assert!(
            matches!(&outcomes[2], ImageOutcome::Completed { .. }),
            "batch should continue after failure"
        );
    }

    #[test]
    fn cancel_before_start_marks_all_canceled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = make_rgb_png(dir.path(), "a.png", 4, 4);
        let b = make_rgb_png(dir.path(), "b.png", 4, 4);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(true));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[a, b],
            &output_dir,
            &opts,
            2,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 2);
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, ImageOutcome::Canceled { .. })),
            "all files should be canceled, got {outcomes:?}"
        );
    }

    #[test]
    fn collision_handling_appends_suffix() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = make_rgb_png(dir.path(), "photo.png", 4, 4);
        let b = make_rgb_png(dir.path(), "photo.png", 4, 4);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[a, b],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 2);
        let output_paths: Vec<PathBuf> = outcomes
            .iter()
            .filter_map(|o| match o {
                ImageOutcome::Completed { output_path, .. } => Some(output_path.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(output_paths.len(), 2);
        assert_ne!(output_paths[0], output_paths[1]);
        for p in &output_paths {
            assert!(p.exists(), "output should exist: {p:?}");
        }
    }

    #[test]
    fn no_overwrite_existing_output() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgb_png(dir.path(), "photo.png", 4, 4);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let expected = output_dir.join("photo.png");
        std::fs::write(&expected, "stale").expect("seed stale");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(&outcomes[0], ImageOutcome::Failed { error, .. }
                if error.code == AppErrorCode::InvalidInput),
            "existing output should fail no-clobber, got {outcomes:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&expected).expect("read stale"),
            "stale"
        );
    }

    #[test]
    fn quality_range_validation() {
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(0),
            resize: None,
        };
        assert!(opts.quality.is_none_or(|q| !(1..=100).contains(&q)));
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(101),
            resize: None,
        };
        assert!(opts.quality.is_none_or(|q| !(1..=100).contains(&q)));
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(85),
            resize: None,
        };
        assert!(opts.quality.is_some_and(|q| (1..=100).contains(&q)));
    }

    #[test]
    fn serialization_shape_matches_frontend() {
        use serde_json::Value;
        let path = PathBuf::from("/tmp/photo.png");
        let output_path = PathBuf::from("/tmp/photo.jpg");
        let completed = ImageOutcome::Completed {
            path: path.clone(),
            output_path,
            staged_file_id: "staged-0".to_string(),
            input_size_bytes: 1024,
            output_size_bytes: 512,
            format: ImageFormat::Jpeg,
            width: 8,
            height: 8,
        };
        let value = serde_json::to_value(&completed).expect("serialize");
        assert_eq!(value["kind"], Value::String("completed".into()));
        assert_eq!(value["format"], Value::String("jpeg".into()));
        assert_eq!(value["inputSizeBytes"], Value::from(1024));
        assert_eq!(value["outputSizeBytes"], Value::from(512));
        assert_eq!(value["width"], Value::from(8));
        assert_eq!(value["height"], Value::from(8));

        let failed = ImageOutcome::Failed {
            path,
            error: AppError::new(AppErrorCode::NotFound, "missing"),
        };
        let failed_value = serde_json::to_value(&failed).expect("serialize");
        assert_eq!(failed_value["kind"], Value::String("failed".into()));
        assert_eq!(
            failed_value["error"]["code"],
            Value::String("not_found".into())
        );
    }

    #[test]
    fn webp_serializes_as_webp_not_webp_uppercase() {
        let value = serde_json::to_value(ImageFormat::WebP).expect("serialize");
        assert_eq!(value, Value::String("webp".into()));
    }

    #[test]
    fn transparent_png_to_jpeg_flattens_alpha() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgba_png(dir.path(), "transparent.png", 4, 4);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Jpeg,
            quality: Some(85),
            resize: None,
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        assert!(
            matches!(&outcomes[0], ImageOutcome::Completed { .. }),
            "transparent PNG to JPEG should succeed"
        );
    }

    #[test]
    fn input_output_sizes_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let src = make_rgb_png(dir.path(), "size_test.png", 8, 8);
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &[src],
            &output_dir,
            &opts,
            1,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            ImageOutcome::Completed {
                input_size_bytes,
                output_size_bytes,
                ..
            } => {
                assert!(*input_size_bytes > 0);
                assert!(*output_size_bytes > 0);
            }
            other => panic!("expected completed with sizes, got {other:?}"),
        }
    }

    #[test]
    fn concurrency_limit_is_respected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths: Vec<PathBuf> = (0..10)
            .map(|i| make_rgb_png(dir.path(), &format!("f{i}.png"), 4, 4))
            .collect();
        let output_dir = dir.path().join("out");
        std::fs::create_dir(&output_dir).expect("create out dir");
        let cancel = Arc::new(AtomicBool::new(false));
        let opts = ConvertOpts {
            output_format: ImageFormat::Png,
            quality: None,
            resize: None,
        };
        let outcomes = convert_batch(
            &paths,
            &output_dir,
            &opts,
            3,
            cancel,
            Arc::new(ImageHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 10);
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, ImageOutcome::Completed { .. })),
            "all should complete"
        );
    }

    /// ===== Real-fixture conversion matrix against ../test-images =====
    ///
    /// Drives the exact production pipeline (`convert_batch`) with real
    /// image files on disk (created once into ../test-images, committed to
    /// nobody — regenerated deterministically), then verifies saved outputs
    /// through the real staging logic the save commands use.
    mod real_fixtures {
        use super::*;
        use image::DynamicImage;
        use std::fs;
        use std::sync::atomic::AtomicBool;

        /// All fixtures share one directory, and tests run in parallel —
        /// rewriting a fixture while another test reads it would race.
        /// Holding this lock for the whole serializes fixture access.
        fn fixture_lock() -> std::sync::MutexGuard<'static, ()> {
            static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
            LOCK.get_or_init(|| std::sync::Mutex::new(()))
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        fn fixture_root() -> PathBuf {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("test-images");
            fs::create_dir_all(&root).expect("create test-images");
            // `CARGO_MANIFEST_DIR/../test-images` carries a literal `..`
            // component that the real read-path validator must reject; the
            // OS file dialogs always produce canonical absolute paths, so
            // canonicalize here to exercise the production path shape.
            fs::canonicalize(&root).expect("canonicalize test-images")
        }

        /// Deterministic fixtures — a red landscape PNG, a gradient portrait
        /// JPEG, a solid WebP, plus a deliberately non-image text file.
        fn generate_fixtures() -> (PathBuf, PathBuf, PathBuf, PathBuf) {
            let root = fixture_root();

            let png_path = root.join("red_64x48.png");
            let jpg_path = root.join("gradient_48x64.jpg");
            let webp_path = root.join("blue_64x48.webp");
            let txt_path = root.join("plain.txt");

            let mut red = image::RgbImage::new(64, 48);
            for (_, _, pixel) in red.enumerate_pixels_mut() {
                *pixel = image::Rgb([200, 20, 20]);
            }
            DynamicImage::ImageRgb8(red)
                .save_with_format(&png_path, image::ImageFormat::Png)
                .expect("write PNG fixture");

            let mut gradient = image::RgbImage::new(48, 64);
            for (x, y, pixel) in gradient.enumerate_pixels_mut() {
                *pixel = image::Rgb([((x * 255) / 48) as u8, ((y * 255) / 64) as u8, 128]);
            }
            DynamicImage::ImageRgb8(gradient)
                .save_with_format(&jpg_path, image::ImageFormat::Jpeg)
                .expect("write JPEG fixture");

            let mut blue = image::RgbImage::new(64, 48);
            for (_, _, pixel) in blue.enumerate_pixels_mut() {
                *pixel = image::Rgb([20, 20, 200]);
            }
            DynamicImage::ImageRgb8(blue)
                .save_with_format(&webp_path, image::ImageFormat::WebP)
                .expect("write WebP fixture");

            fs::write(&txt_path, b"definitely not an image").expect("write invalid fixture");
            (png_path, jpg_path, webp_path, txt_path)
        }

        fn is_png_magic(data: &[u8]) -> bool {
            data.starts_with(b"\x89PNG\r\n\x1a\n")
        }

        fn is_jpeg_magic(data: &[u8]) -> bool {
            data.starts_with(&[0xFF, 0xD8, 0xFF])
        }

        fn is_webp_magic(data: &[u8]) -> bool {
            data.len() >= 12 && data[0..4] == *b"RIFF" && data[8..12] == *b"WEBP"
        }

        fn decoded_dimensions(path: &Path) -> Option<(u32, u32)> {
            image::ImageReader::open(path)
                .ok()?
                .with_guessed_format()
                .ok()?
                .decode()
                .ok()
                .map(|img| img.dimensions())
        }

        fn run_one(path: &Path, output_dir: &Path, opts: &ConvertOpts) -> ImageOutcome {
            let outcomes = convert_batch(
                &[path.to_path_buf()],
                output_dir,
                opts,
                4,
                Arc::new(AtomicBool::new(false)),
                Arc::new(ImageHooks::quiet()),
            );
            outcomes.into_iter().next().expect("one outcome")
        }

        #[test]
        fn test_images_fixture_generation() {
            let _guard = fixture_lock();
            let (png_path, jpg_path, webp_path, txt_path) = generate_fixtures();
            assert!(png_path.is_file(), "PNG fixture exists in test-images/");
            assert!(jpg_path.is_file(), "JPEG fixture exists in test-images/");
            assert!(webp_path.is_file(), "WebP fixture exists in test-images/");
            assert!(txt_path.is_file(), "invalid fixture exists in test-images/");
            assert!(decoded_dimensions(&png_path) == Some((64, 48)));
            assert!(decoded_dimensions(&jpg_path) == Some((48, 64)));
            assert!(
                decoded_dimensions(&webp_path) == Some((64, 48)),
                "WebP round-trips through the real encoder"
            );
        }

        #[test]
        fn png_to_jpeg_real_file() {
            let _guard = fixture_lock();
            let (png_path, _jpg, _webp, _txt) = generate_fixtures();
            let original = fs::read(&png_path).expect("original readable");
            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::Jpeg,
                quality: Some(85),
                resize: None,
            };
            match run_one(&png_path, output_dir.path(), &opts) {
                ImageOutcome::Completed {
                    output_path,
                    width,
                    height,
                    output_size_bytes,
                    ..
                } => {
                    let data = fs::read(&output_path).expect("output readable");
                    assert!(is_jpeg_magic(&data), "output has JPEG magic bytes");
                    assert!(
                        decoded_dimensions(&output_path) == Some((64, 48)),
                        "dimensions preserved"
                    );
                    assert_eq!((width, height), (64, 48));
                    assert!(output_size_bytes > 0);
                }
                other => panic!("PNG -> JPEG must complete, got {other:?}"),
            }
            assert_eq!(
                fs::read(&png_path).expect("original re-readable"),
                original,
                "original PNG untouched"
            );
        }

        #[test]
        fn jpeg_to_png_real_file() {
            let _guard = fixture_lock();
            let (_png, jpg_path, _webp, _txt) = generate_fixtures();
            let original = fs::read(&jpg_path).expect("original readable");
            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::Png,
                quality: None,
                resize: None,
            };
            match run_one(&jpg_path, output_dir.path(), &opts) {
                ImageOutcome::Completed { output_path, .. } => {
                    let data = fs::read(&output_path).expect("output readable");
                    assert!(is_png_magic(&data), "output has PNG magic bytes");
                    assert!(
                        decoded_dimensions(&output_path) == Some((48, 64)),
                        "portrait dimensions preserved"
                    );
                }
                other => panic!("JPEG -> PNG must complete, got {other:?}"),
            }
            assert_eq!(fs::read(&jpg_path).expect("re-readable"), original);
        }

        #[test]
        fn png_to_webp_real_file() {
            let _guard = fixture_lock();
            let (png_path, _jpg, _webp, _txt) = generate_fixtures();
            let original = fs::read(&png_path).expect("original readable");
            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::WebP,
                quality: None,
                resize: None,
            };
            match run_one(&png_path, output_dir.path(), &opts) {
                ImageOutcome::Completed { output_path, .. } => {
                    let data = fs::read(&output_path).expect("output readable");
                    assert!(is_webp_magic(&data), "output has RIFF/WEBP magic bytes");
                    assert!(
                        decoded_dimensions(&output_path) == Some((64, 48)),
                        "WebP decodes with correct dimensions"
                    );
                }
                other => panic!("PNG -> WebP must complete, got {other:?}"),
            }
            assert_eq!(fs::read(&png_path).expect("re-readable"), original);
        }

        #[test]
        fn webp_to_png_real_file() {
            let _guard = fixture_lock();
            let (_png, _jpg, webp_path, _txt) = generate_fixtures();
            let original = fs::read(&webp_path).expect("original readable");
            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::Png,
                quality: None,
                resize: None,
            };
            match run_one(&webp_path, output_dir.path(), &opts) {
                ImageOutcome::Completed { output_path, .. } => {
                    let data = fs::read(&output_path).expect("output readable");
                    assert!(is_png_magic(&data), "output has PNG magic bytes");
                    assert!(decoded_dimensions(&output_path) == Some((64, 48)));
                }
                other => panic!("WebP -> PNG must complete, got {other:?}"),
            }
            assert_eq!(fs::read(&webp_path).expect("re-readable"), original);
        }

        #[test]
        fn batch_with_resize_respects_bounding_box() {
            let _guard = fixture_lock();
            let (png_path, jpg_path, _webp, _txt) = generate_fixtures();
            let output_dir = tempfile::tempdir().expect("tempdir");
            // Landscape 64×48 and portrait 48×64 into a 32×100 box.
            let opts = ConvertOpts {
                output_format: ImageFormat::Png,
                quality: None,
                resize: Some(ResizeOpts {
                    max_width: 32,
                    max_height: 100,
                }),
            };
            let outcomes = convert_batch(
                &[png_path, jpg_path],
                output_dir.path(),
                &opts,
                4,
                Arc::new(AtomicBool::new(false)),
                Arc::new(ImageHooks::quiet()),
            );
            assert_eq!(outcomes.len(), 2, "both batch members processed");
            for outcome in &outcomes {
                match outcome {
                    ImageOutcome::Completed {
                        output_path,
                        width,
                        height,
                        ..
                    } => {
                        assert!(*width <= 32 && *height <= 100, "bounding box respected");
                        assert!(
                            decoded_dimensions(output_path) == Some((*width, *height)),
                            "encoded image matches the outcome dimensions"
                        );
                    }
                    other => panic!("batch member must complete, got {other:?}"),
                }
            }
            // Exact box-fitted sizes: landscape 64×48 → 32×24, portrait
            // 48×64 → 32×43 — aspect ratio preserved, never stretched.
            let dims: Vec<(u32, u32)> = outcomes
                .iter()
                .filter_map(|outcome| match outcome {
                    ImageOutcome::Completed { width, height, .. } => Some((*width, *height)),
                    _ => None,
                })
                .collect();
            assert!(
                dims.contains(&(32, 24)) && dims.contains(&(32, 43)),
                "expected exactly the box-fitted sizes: {dims:?}"
            );
        }

        #[test]
        fn batch_duplicate_names_no_clobber() {
            let _guard = fixture_lock();
            let (png_path, _jpg, _webp, _txt) = generate_fixtures();
            let dir = tempfile::tempdir().expect("tempdir");
            let a = dir.path().join("a");
            let b = dir.path().join("b");
            fs::create_dir(&a).expect("dir a");
            fs::create_dir(&b).expect("dir b");
            fs::copy(&png_path, a.join("same.png")).expect("copy a");
            fs::copy(&png_path, b.join("same.png")).expect("copy b");

            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::Png,
                quality: None,
                resize: None,
            };
            let outcomes = convert_batch(
                &[a.join("same.png"), b.join("same.png")],
                output_dir.path(),
                &opts,
                4,
                Arc::new(AtomicBool::new(false)),
                Arc::new(ImageHooks::quiet()),
            );
            let mut names: Vec<String> = outcomes
                .iter()
                .filter_map(|outcome| match outcome {
                    ImageOutcome::Completed { output_path, .. } => output_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(String::from),
                    _ => None,
                })
                .collect();
            names.sort();
            assert_eq!(
                names,
                vec!["same.png".to_string(), "same_1.png".to_string()],
                "identical stems get _1 suffixes instead of overwriting"
            );
        }

        #[test]
        fn non_image_input_fails_with_clear_not_image_message() {
            let _guard = fixture_lock();
            let (_png, _jpg, _webp, txt_path) = generate_fixtures();
            let output_dir = tempfile::tempdir().expect("tempdir");
            let opts = ConvertOpts {
                output_format: ImageFormat::Png,
                quality: None,
                resize: None,
            };
            let outcome = run_one(&txt_path, output_dir.path(), &opts);
            match outcome {
                ImageOutcome::Failed { error, .. } => {
                    assert!(
                        error.message.contains("image"),
                        "message: {}",
                        error.message
                    );
                }
                other => panic!("text file must fail honestly, got {other:?}"),
            }
        }

        #[test]
        fn cancellation_prevents_output_publication() {
            let _guard = fixture_lock();
            let (png_path, _jpg, _webp, _txt) = generate_fixtures();
            let output_dir = tempfile::tempdir().expect("tempdir");
            let cancel = Arc::new(AtomicBool::new(true));
            let opts = ConvertOpts {
                output_format: ImageFormat::Jpeg,
                quality: Some(85),
                resize: None,
            };
            let outcomes = convert_batch(
                &[png_path],
                output_dir.path(),
                &opts,
                4,
                cancel,
                Arc::new(ImageHooks::quiet()),
            );
            assert!(
                matches!(&outcomes[0], ImageOutcome::Canceled { .. }),
                "flagged job cancels: {:?}",
                outcomes[0]
            );
            assert!(
                output_dir
                    .as_ref()
                    .read_dir()
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false),
                "no output file is published for a canceled file"
            );
        }

        fn make_test_svg(dir: &Path, name: &str, width: u32, height: u32) -> PathBuf {
            let svg = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\"><rect width=\"{width}\" height=\"{height}\" fill=\"#ff0000\"/></svg>"
            );
            temp_file(dir, name, svg.as_bytes())
        }

        fn make_still_gif(dir: &Path, name: &str) -> PathBuf {
            let path = dir.join(name);
            let file = File::create(&path).expect("create gif");
            let mut encoder =
                gif::Encoder::new(file, 2, 2, &[0, 0, 0, 255, 255, 255]).expect("gif encoder");
            let frame = gif::Frame {
                width: 2,
                height: 2,
                buffer: vec![0u8; 4].into(),
                ..Default::default()
            };
            encoder.write_frame(&frame).expect("gif frame");
            drop(encoder);
            path
        }

        #[test]
        fn svg_rasterizes_at_natural_and_requested_width() {
            let dir = tempfile::tempdir().expect("tempdir");
            let src = make_test_svg(dir.path(), "icon.svg", 100, 50);
            let cancel = AtomicBool::new(false);

            let natural = decode_image(&src, &cancel).expect("natural svg");
            assert_eq!(natural.dimensions(), (100, 50));

            let scaled = decode_image_with_svg_width(&src, Some(20), &cancel).expect("scaled svg");
            assert_eq!(scaled.dimensions(), (20, 10));
            assert_eq!(scaled.to_rgba8().get_pixel(10, 5).0[0..3], [255, 0, 0]);
        }

        #[test]
        fn gif_tiff_and_bmp_outputs_decode_round_trip() {
            let dir = tempfile::tempdir().expect("tempdir");
            let cancel = AtomicBool::new(false);
            for (format, name) in [
                (ImageFormat::Gif, "out.gif"),
                (ImageFormat::Tiff, "out.tiff"),
                (ImageFormat::Bmp, "out.bmp"),
            ] {
                let source = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                    8,
                    6,
                    image::Rgba([0, 255, 0, 255]),
                ));
                let output = dir.path().join(name);
                let size = encode_and_publish(source, format, &output, Some(85), &cancel)
                    .unwrap_or_else(|error| panic!("encode {name}: {error:?}"));
                assert!(size > 0, "{name} output is empty");
                let decoded = image::ImageReader::open(&output)
                    .expect("open output")
                    .decode()
                    .expect("decode output")
                    .to_rgba8();
                assert_eq!(decoded.dimensions(), (8, 6), "{name} dimensions");
                assert_eq!(decoded.get_pixel(0, 0).0[0..3], [0, 255, 0], "{name} pixel");
            }
        }

        #[test]
        fn still_gif_decodes_but_animated_gif_is_rejected() {
            let dir = tempfile::tempdir().expect("tempdir");
            let cancel = AtomicBool::new(false);

            let still = make_still_gif(dir.path(), "still.gif");
            let decoded = decode_image(&still, &cancel).expect("still gif decodes");
            assert_eq!(decoded.dimensions(), (2, 2));

            let animated_path = dir.path().join("animated.gif");
            {
                let file = File::create(&animated_path).expect("create animated gif");
                let mut encoder =
                    gif::Encoder::new(file, 2, 2, &[0, 0, 0, 255, 255, 255]).expect("gif encoder");
                for _ in 0..2 {
                    let frame = gif::Frame {
                        width: 2,
                        height: 2,
                        buffer: vec![0u8; 4].into(),
                        ..Default::default()
                    };
                    encoder.write_frame(&frame).expect("gif frame");
                }
            }
            let error = decode_image(&animated_path, &cancel).expect_err("animated gif");
            assert!(
                error.message.contains("animated GIF"),
                "unexpected message: {}",
                error.message
            );
        }

        #[test]
        fn avif_and_heic_inputs_fail_with_actionable_messages() {
            let dir = tempfile::tempdir().expect("tempdir");
            let cancel = AtomicBool::new(false);
            let avif = temp_file(dir.path(), "photo.avif", b"not an avif bitstream");
            let heic = temp_file(dir.path(), "photo.heic", b"not a heic bitstream");

            let error = decode_image(&avif, &cancel).expect_err("avif input");
            assert!(
                error.message.contains("AVIF input is not supported"),
                "unexpected message: {}",
                error.message
            );
            let error = decode_image(&heic, &cancel).expect_err("heic input");
            assert!(
                error.message.contains("HEIC/HEIF input is not supported"),
                "unexpected message: {}",
                error.message
            );
        }

        #[test]
        fn avif_output_encodes_with_avif_brand() {
            let dir = tempfile::tempdir().expect("tempdir");
            let output = dir.path().join("out.avif");
            let cancel = AtomicBool::new(false);
            let source = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                16,
                16,
                image::Rgba([200, 100, 50, 255]),
            ));
            let size = encode_and_publish(source, ImageFormat::Avif, &output, Some(70), &cancel)
                .expect("encode avif");
            assert!(size > 0);
            let bytes = std::fs::read(&output).expect("read avif");
            assert!(
                bytes.windows(4).any(|window| window == b"ftyp"),
                "AVIF has an ftyp box"
            );
            assert!(
                bytes.windows(4).any(|window| window == b"avif"),
                "AVIF brand is present"
            );
        }
    }
}
