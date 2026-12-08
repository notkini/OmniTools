//! Pure PDF page operations — merge, split, extract, rotate, reorder (M6)
//! plus the M7 advanced set: metadata, text/HTML conversion, encryption,
//! authorized unlock, page numbers, watermarks, structural compression,
//! and experimental repair.
//!
//! Follows the `imaging.rs` architecture contract: no Tauri types, honest
//! per-file errors, cancellation checkpoints, bounded worker pool, and
//! staged (temp) outputs. Test fixture PDFs are generated here through
//! `lopdf` itself — no committed binaries (PLAN M6 verification note).
//!
//! Engine: `lopdf` (MIT, pure Rust) — object/page surgery only. Render-based
//! work (page rasterization, image downsampling) stays behind the pdfium
//! evaluation gate (Section 6.4) and is NOT in this module — compression is
//! structural-only, and conversion never OCRs scanned pages.

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::encryption::{EncryptionState, EncryptionVersion, Permissions};
use lopdf::xobject;
use lopdf::xref::XrefRecovery;
use lopdf::{
    Dictionary, Document, LoadOptions, Object, ObjectId, SaveOptions, Stream, encode_utf16_be,
};
use rand::RngExt as _;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Bounded worker pool size — same as the hasher/converter batches.
pub const MAX_CONCURRENCY: usize = 4;

/// Static counter for unique staged-file ids (per process, like imaging.rs).
static STAGED_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_staged_id() -> String {
    let n = STAGED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("staged-{n}")
}

// ---------- operation model (wire) ----------

/// How a `Split` batch materializes its page selections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitMode {
    /// One output file per written range: `1-3,5` → `name_pages_1-3.pdf`,
    /// `name_pages_5.pdf`.
    Range,
    /// One output file per selected page: `1-3` → three single-page files.
    Page,
}

// ---------- M7 advanced-operation wire model ----------

/// Output format of the Convert operation (PDF → Text/HTML).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConvertFormat {
    Text,
    Html,
}

impl ConvertFormat {
    fn extension(self) -> &'static str {
        match self {
            ConvertFormat::Text => "txt",
            ConvertFormat::Html => "html",
        }
    }
}

/// Fill colour of a text stamp (watermark / page numbers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampColor {
    Black,
    DarkGray,
    Red,
}

impl StampColor {
    /// RGB fill in 0..1 components.
    fn components(self) -> (f64, f64, f64) {
        match self {
            StampColor::Black => (0.0, 0.0, 0.0),
            StampColor::DarkGray => (0.35, 0.35, 0.35),
            StampColor::Red => (0.80, 0.05, 0.05),
        }
    }
}

/// Which of the nine visual page positions a stamp or page number lands on.
/// Positions are *visual*: on a page with a nonzero `/Rotate`, "bottom center"
/// still means the visually bottom-centre spot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StampAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    MiddleLeft,
    Center,
    MiddleRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl StampAnchor {
    /// Horizontal fraction: `-1` (left) / `0` (centre) / `1` (right).
    /// Vertical fraction: `-1` (bottom) / `0` (middle) / `1` (top).
    fn fractions(self) -> (i8, i8) {
        match self {
            StampAnchor::TopLeft => (-1, 1),
            StampAnchor::TopCenter => (0, 1),
            StampAnchor::TopRight => (1, 1),
            StampAnchor::MiddleLeft => (-1, 0),
            StampAnchor::Center => (0, 0),
            StampAnchor::MiddleRight => (1, 0),
            StampAnchor::BottomLeft => (-1, -1),
            StampAnchor::BottomCenter => (0, -1),
            StampAnchor::BottomRight => (1, -1),
        }
    }
}

/// What a watermark stamps with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkKind {
    Text,
    Image,
}

/// Metadata fields for the Metadata operation. A `None` field is left
/// unchanged; a `Some` replaces the value (dates pre-validated per file).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetaEdit {
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub modification_date: Option<String>,
}

impl MetaEdit {
    fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.author.is_none()
            && self.subject.is_none()
            && self.keywords.is_none()
            && self.creator.is_none()
            && self.producer.is_none()
            && self.creation_date.is_none()
            && self.modification_date.is_none()
    }
}

/// Page numbering settings. `{n}` and `{total}` are the supported format
/// tokens; positioning matches `StampAnchor` semantics (visual page space).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageNumbersOptions {
    pub format: String,
    pub start: u32,
    pub font_size: i16,
    pub position: StampAnchor,
    pub margin_pt: i16,
}

/// Watermark settings. Text mode uses `text`; image mode reads `image_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatermarkOptions {
    pub kind: WatermarkKind,
    pub text: String,
    pub image_path: String,
    pub color: StampColor,
    pub font_size: i16,
    /// Image width as a percent (5–300) of the page's visual width; height
    /// follows the image's own aspect ratio.
    pub scale_percent: i16,
    /// 0 (invisible) – 100 (opaque).
    pub opacity_percent: i16,
    /// Stamp rotation in degrees, counter-clockwise as displayed.
    pub rotation_degrees: i16,
    pub position: StampAnchor,
    /// Distance from the page edge in points, 0–300.
    pub margin_pt: i16,
}

/// The page operation for a whole batch. Wire shape (serde): the object is
/// `{"op": "split", "ranges": "1-3,5", "mode": "range"}` etc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PdfOp {
    Split {
        ranges: String,
        mode: SplitMode,
    },
    Extract {
        pages: String,
    },
    Rotate {
        degrees: i16,
        pages: String,
    },
    Reorder {
        order: String,
    },
    /// Writes editable Info-dictionary fields (blank selections stay).
    Metadata(MetaEdit),
    /// Extracts the native text layer as a `.txt` or minimal `.html` file.
    /// Pages without text are marked in the output, never OCR'd (M17).
    Convert {
        format: ConvertFormat,
    },
    /// Encrypts with AES-256 (PDF 2.0, revision 6). Passwords live only in
    /// this value for the batch run — never logged, echoed, or persisted.
    Protect {
        options: ProtectOptions,
    },
    /// Removes encryption — only with the correct user/owner password.
    Unlock {
        password: String,
    },
    PageNumbers(PageNumbersOptions),
    Watermark(WatermarkOptions),
    /// Structural compression only: re-encode streams, prune unused objects,
    /// object/xref streams. No image downsampling — reported honestly.
    Compress,
    /// Experimental best-effort repair of damaged documents. Always writes
    /// a copy; the source file is only ever read.
    Repair,
}

/// Password-protection settings for one batch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtectOptions {
    /// Opens the document (the "user password"). Required together with an
    /// owner password.
    pub password: String,
    /// Restricts permissions; empty string = no owner password.
    pub owner_password: String,
    pub allow_print: bool,
    pub allow_copy: bool,
    pub allow_modify: bool,
}

/// One staged output of a completed file (a split can produce several).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputEntry {
    pub staged_file_id: String,
    pub output_path: PathBuf,
    /// Human label of what the file holds, e.g. "pages 1-3" or "page 5".
    pub label: String,
    /// Page count of the produced document (always counted when complete).
    pub page_count: u32,
}

/// Terminal outcome per input path, order-preserving. `kind` is the wire
/// discriminator the frontend switches on (same contract as `ImageOutcome`).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PdfOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        path: PathBuf,
        outputs: Vec<OutputEntry>,
    },
    #[serde(rename_all = "camelCase")]
    Failed { path: PathBuf, error: AppError },
    #[serde(rename_all = "camelCase")]
    Canceled { path: PathBuf },
}

// ---------- page-range parsing (pure, heavily tested) ----------

/// Parses one page number token (1-based, trimmed).
fn parse_page_number(token: &str, context: &str) -> Result<u32, AppError> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("{context}: empty page number"),
        ));
    }
    trimmed.parse::<u32>().map_err(|_| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("{context}: not a valid page number: '{trimmed}'"),
        )
    })
}

/// Parses a page-range spec (`"1-3,5,8-"`) into inclusive 1-based closed
/// ranges within `page_count`. Open-ended ranges (`8-`) close at the last
/// page. Explicit ends beyond the document are rejected as invalid input,
/// never silently clipped.
pub fn parse_ranges(spec: &str, page_count: u32) -> Result<Vec<(u32, u32)>, AppError> {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for token in spec.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if let Some((start_token, end_token)) = token.split_once('-') {
            let context = format!("range '{token}'");
            let start = parse_page_number(start_token, &context)?;
            let end = if end_token.trim().is_empty() {
                page_count
            } else {
                parse_page_number(end_token, &context)?
            };
            if start == 0 {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{context}: page numbers start at 1"),
                ));
            }
            if start > page_count {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{context}: this document has {page_count} pages"),
                ));
            }
            if start > end {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{context}: start of range is after its end"),
                ));
            }
            if end > page_count {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{context}: this document has {page_count} pages"),
                ));
            }
            ranges.push((start, end));
        } else {
            let context = format!("page selection '{token}'");
            let page = parse_page_number(token, &context)?;
            if page == 0 || page > page_count {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{context}: this document has {page_count} pages"),
                ));
            }
            ranges.push((page, page));
        }
    }
    if ranges.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "no page ranges were provided",
        ));
    }
    Ok(ranges)
}

/// Dedupes and expands ranges into an ascending page set.
pub fn pages_from_ranges(ranges: &[(u32, u32)]) -> Vec<u32> {
    let mut set = BTreeSet::new();
    for (start, end) in ranges {
        for page in *start..=*end {
            set.insert(page);
        }
    }
    set.into_iter().collect()
}

/// Compacts an ascending page set into a short human label: `[1,2,3,5]` →
/// "pages 1-3,5".
fn summarize_pages(pages: &[u32]) -> String {
    if pages.is_empty() {
        return String::from("no pages");
    }
    let mut parts: Vec<String> = Vec::new();
    let mut run_start = pages[0];
    let mut previous = pages[0];
    for &page in &pages[1..] {
        if page == previous + 1 {
            previous = page;
            continue;
        }
        if run_start == previous {
            parts.push(format!("{run_start}"));
        } else {
            parts.push(format!("{run_start}-{previous}"));
        }
        run_start = page;
        previous = page;
    }
    if run_start == previous {
        parts.push(format!("{run_start}"));
    } else {
        parts.push(format!("{run_start}-{previous}"));
    }
    format!("pages {}", parts.join(","))
}

/// Parses a `Reorder` order spec: either the keyword `reverse` or a
/// comma-separated permutation that names every page exactly once.
pub fn parse_order(spec: &str, page_count: u32) -> Result<Vec<u32>, AppError> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "no page order was provided",
        ));
    }
    if trimmed.eq_ignore_ascii_case("reverse") {
        return Ok((1..=page_count).rev().collect());
    }
    let mut order: Vec<u32> = Vec::new();
    let mut seen = BTreeSet::new();
    for token in trimmed.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        let page = parse_page_number(token, "page order")?;
        if page == 0 || page > page_count {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!(
                    "page order: page {page} does not exist (this document has {page_count} pages)"
                ),
            ));
        }
        if !seen.insert(page) {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("page order: page {page} is listed more than once"),
            ));
        }
        order.push(page);
    }
    if order.len() != page_count as usize {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "page order: every page must appear exactly once (got {} of {page_count})",
                order.len()
            ),
        ));
    }
    Ok(order)
}

// ---------- loading & error mapping ----------

/// Loads a PDF for processing. Password-protected documents fail with a
/// clear per-file error — OmniTools processes only what it can read without
/// credentials; unprotection is future work (M7), never silent decryption.
pub fn load_document(path: &Path) -> Result<Document, AppError> {
    let doc = Document::load(path).map_err(|error| map_load_error(path, error))?;
    if doc.is_encrypted() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: password-protected (encrypted) PDFs are not supported",
                path.display()
            ),
        ));
    }
    if doc.get_pages().is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("{}: the PDF has no pages", path.display()),
        ));
    }
    Ok(doc)
}

/// Maps a raw `lopdf` load failure onto the app error model. `pub(crate)`:
/// the thin command shells (metadata inspector) reuse the same wording.
pub(crate) fn map_load_error(path: &Path, error: lopdf::Error) -> AppError {
    match error {
        lopdf::Error::InvalidPassword
        | lopdf::Error::AlreadyEncrypted
        | lopdf::Error::Decryption(_) => AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: password-protected (encrypted) PDFs are not supported",
                path.display()
            ),
        ),
        lopdf::Error::IO(io) => match io.kind() {
            std::io::ErrorKind::NotFound
            | std::io::ErrorKind::PermissionDenied
            | std::io::ErrorKind::IsADirectory => AppError::from_io_with_path(&io, path),
            _ => AppError::new(
                AppErrorCode::Io,
                format!("cannot read {}: {io}", path.display()),
            ),
        },
        lopdf::Error::Parse(_) | lopdf::Error::Decompress(_) => AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: not a valid PDF file (it may be corrupt)",
                path.display()
            ),
        ),
        other => AppError::new(
            AppErrorCode::InvalidInput,
            format!("{}: cannot process this PDF ({other})", path.display()),
        ),
    }
}

// ---------- document surgery helpers ----------

/// Clones `doc` and removes every page outside `keep` (validated against the
/// document). Deleted pages and their now-unreachable contents are pruned.
fn subset_document(doc: &Document, keep: &[u32]) -> Result<Document, AppError> {
    let count = doc.get_pages().len() as u32;
    for &page in keep {
        if page == 0 || page > count {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("page {page} does not exist (this document has {count} pages)"),
            ));
        }
    }
    let mut subset = doc.clone();
    let to_delete: Vec<u32> = (1..=count).filter(|p| !keep.contains(p)).collect();
    if !to_delete.is_empty() {
        subset.delete_pages(&to_delete);
    }
    subset.prune_objects();
    Ok(subset)
}

/// Walks up the page tree to find the effective `/Rotate` value (0 when
/// absent or malformed anywhere on the chain).
fn effective_rotation(doc: &Document, page_id: ObjectId) -> i64 {
    let mut cursor = page_id;
    for _ in 0..256 {
        let dict = match doc.get_dictionary(cursor) {
            Ok(dict) => dict,
            Err(_) => return 0,
        };
        if let Ok(value) = dict.get(b"Rotate").and_then(Object::as_i64) {
            return value;
        }
        match dict.get(b"Parent").and_then(Object::as_reference) {
            Ok(parent) => cursor = parent,
            Err(_) => return 0,
        }
    }
    0
}

/// Normalizes any rotation value into `0 / 90 / 180 / 270` degrees.
fn normalize_rotation(value: i64) -> u32 {
    // `rem_euclid` keeps the result non-negative for negatives like -90.
    u32::try_from(value.rem_euclid(360)).unwrap_or(0)
}

/// Rebuilds the page tree with pages in `order` (a validated permutation).
/// Every page is re-parented under one fresh flat `/Pages` root — this is
/// depth-agnostic, so it also flattens nested trees on purpose.
fn rebuild_page_order(doc: &mut Document, order: &[u32]) -> Result<(), AppError> {
    let current = doc.get_pages();
    let page_ids: Vec<ObjectId> = order
        .iter()
        .map(|page| {
            current.get(page).copied().ok_or_else(|| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("page {page} does not exist"),
                )
            })
        })
        .collect::<Result<Vec<_>, AppError>>()?;

    let mut root = Dictionary::new();
    root.set("Type", Object::from("Pages".to_string()));
    root.set(
        "Kids",
        page_ids
            .iter()
            .map(|id| Object::Reference(*id))
            .collect::<Vec<_>>(),
    );
    root.set("Count", order.len() as i64);

    doc.max_id += 1;
    let root_id: ObjectId = (doc.max_id, 0);
    doc.objects.insert(root_id, Object::Dictionary(root));

    for page_id in &page_ids {
        let page = match doc.get_object_mut(*page_id) {
            Ok(page) => page,
            Err(_) => {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "malformed page object",
                ));
            }
        };
        let dict = page
            .as_dict_mut()
            .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed page object"))?;
        dict.set("Parent", Object::Reference(root_id));
    }

    let catalog = doc
        .catalog_mut()
        .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed document catalog"))?;
    catalog.set("Pages", Object::Reference(root_id));

    doc.prune_objects();
    Ok(())
}

/// Serializes a document to a staging path. Staging directories are exclusive
/// per batch, so outputs never collide there. Returns the bytes written.
/// (Document-level save — see `op_compress` for the SaveOptions variant.)
fn write_document(doc: &mut Document, output_path: &Path) -> Result<u64, AppError> {
    std::fs::remove_file(output_path).ok();
    doc.save(output_path).map_err(|error| {
        AppError::new(
            AppErrorCode::Io,
            format!("failed to write {}: {error}", output_path.display()),
        )
    })?;
    std::fs::metadata(output_path)
        .map(|meta| meta.len())
        .map_err(|error| AppError::from_io_with_path(&error, output_path))
}

/// Writes an already-serialized text/HTML output to its staging path.
fn write_bytes_file(output_path: &Path, bytes: &[u8]) -> Result<u64, AppError> {
    std::fs::write(output_path, bytes).map_err(|error| {
        AppError::new(
            AppErrorCode::Io,
            format!("failed to write {}: {error}", output_path.display()),
        )
    })?;
    Ok(bytes.len() as u64)
}

// ---------- M7 shared validation & encoding helpers ----------

/// Per-page bound on how far page content may decompress during conversion
/// and content rewriting (same default lopdf itself loads with).
const PAGE_DECOMPRESS_LIMIT: usize = 32 * 1024 * 1024;

/// Cap on the *sum* of extracted text for one Convert run (bytes).
const TEXT_OUTPUT_LIMIT: usize = 64 * 1024 * 1024;

/// Resource names stamps inject into each page's `/Resources` dictionary.
/// The `OmniTools-` prefix cannot collide with names real producers use.
const STAMP_FONT_RES: &[u8] = b"OmniTools-F1";
const STAMP_GS_RES: &[u8] = b"OmniTools-G1";
const STAMP_XOBJ_RES: &[u8] = b"OmniTools-I1";

/// Validates a PDF date string (`D:YYYYMMDDHHmmSS+HH'mm'` or its truncations,
/// with a proper leap-year February check). The frontend has its own
/// validation; this is the authoritative backend gate.
pub fn validate_pdf_date(value: &str) -> Result<(), AppError> {
    let invalid = |part: &str| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "invalid PDF date: {part} (expected D:YYYYMMDD[HHmmSS][+HH'mm']), got '{value}'"
            ),
        )
    };

    let body = value.strip_prefix("D:").unwrap_or(value);
    let bytes = body.as_bytes();
    if bytes.len() < 4 || !bytes[..4].iter().all(u8::is_ascii_digit) {
        return Err(invalid("year (YYYY) is required"));
    }
    let year: i32 = body[..4].parse().map_err(|_| invalid("year"))?;

    let mut rest = &body[4..];
    if rest.is_empty() {
        return Ok(());
    }
    if rest.len() < 2 || !rest[..2].bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("month (MM)"));
    }
    let month: u32 = rest[..2].parse().map_err(|_| invalid("month"))?;
    if !(1..=12).contains(&month) {
        return Err(invalid("month must be 01-12"));
    }
    rest = &rest[2..];
    if rest.is_empty() {
        return Ok(());
    }
    if rest.len() < 2 || !rest[..2].bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("day (DD)"));
    }
    let day: u32 = rest[..2].parse().map_err(|_| invalid("day"))?;
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if leap {
                29
            } else {
                28
            }
        }
    };
    if !(1..=max_day).contains(&day) {
        return Err(invalid("day of month"));
    }
    rest = &rest[2..];

    // Optional time: up to three 2-digit fields (hh, mm, ss) with ranges.
    for (name, limit) in [
        ("hour (HH)", 23u32),
        ("minute (mm)", 59),
        ("second (ss)", 59),
    ] {
        if rest.is_empty() {
            return Ok(());
        }
        if rest.len() < 2 || !rest[..2].bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid(name));
        }
        let field: u32 = rest[..2].parse().map_err(|_| invalid(name))?;
        if field > limit {
            return Err(invalid(name));
        }
        rest = &rest[2..];
    }
    if rest.is_empty() {
        return Ok(());
    }

    // Optional UTC offset: `+HH'mm'`, `-HH'mm'`, `+HH'`, `-HH`, or `Z`
    // (PDF truncates from the right, so the minute part is optional).
    if rest == "Z" {
        return Ok(());
    }
    if !(rest.len() >= 3 && (rest.starts_with('+') || rest.starts_with('-'))) {
        return Err(invalid("UTC offset (+HH'mm', -HH'mm', ±HH or Z)"));
    }
    if !rest[1..3].bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("UTC offset hour"));
    }
    let hour: u32 = rest[1..3].parse().map_err(|_| invalid("UTC offset hour"))?;
    if hour > 23 {
        return Err(invalid("UTC offset hour"));
    }
    let tail = &rest[3..];
    if tail.is_empty() {
        return Ok(()); // truncated: `+HH`
    }
    if tail == "'" {
        return Ok(()); // truncated: `+HH'`
    }
    let valid_minute = tail.len() == 4
        && tail.as_bytes()[0] == b'\''
        && tail.as_bytes()[1].is_ascii_digit()
        && tail.as_bytes()[2].is_ascii_digit()
        && tail.as_bytes()[3] == b'\'';
    if !valid_minute {
        return Err(invalid("UTC offset minute"));
    }
    let minute: u32 = tail[1..3]
        .parse()
        .map_err(|_| invalid("UTC offset minute"))?;
    if minute > 59 {
        return Err(invalid("UTC offset minute"));
    }
    Ok(())
}

/// Cryptographically secure random bytes rendered as lowercase hex (trailer
/// `/ID` values, generated at protect time — PDF 2.0 recommends a fresh ID).
fn random_hex(byte_count: usize) -> String {
    let mut bytes = vec![0u8; byte_count];
    rand::rng().fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Encodes an Info-dictionary *text string*: plain bytes for ASCII (the
/// PDFDocEncoding-superset case every reader handles) and UTF-16BE with BOM
/// for anything else, exactly what `decode_text_string` reverses.
fn encode_pdf_text(value: &str) -> Vec<u8> {
    if value.is_ascii() {
        value.as_bytes().to_vec()
    } else {
        let mut out = Vec::with_capacity(2 + 2 * value.chars().count());
        encode_utf16_be(value, &mut out);
        out
    }
}

/// Encodes stamp text for the standard Helvetica font (WinAnsiEncoding).
/// Characters outside WinAnsi are rejected honestly rather than mangled.
fn encode_winansi(value: &str) -> Result<Vec<u8>, AppError> {
    let unencodable = |character: &str| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "character '{character}' cannot be encoded in the PDF standard font's character set (WinAnsi); use a symbol from Latin-1"
            ),
        )
    };
    let mut out = Vec::with_capacity(value.len());
    for character in value.chars() {
        let code = match character {
            '\u{20}'..='\u{7E}' => u32::from(character),
            '\u{A0}'..='\u{FF}' => u32::from(character),
            '\u{20AC}' => 0x80, // euro sign
            '\u{201A}' => 0x82, // ‚
            '\u{192}' => 0x83,  // ƒ
            '\u{201E}' => 0x84, // „
            '\u{2026}' => 0x85, // …
            '\u{2020}' => 0x86, // †
            '\u{2021}' => 0x87, // ‡
            '\u{2C6}' => 0x88,  // ˆ
            '\u{2030}' => 0x89, // ‰
            '\u{160}' => 0x8A,  // Š
            '\u{2039}' => 0x8B, // ‹
            '\u{152}' => 0x8C,  // Œ
            '\u{17D}' => 0x8E,  // Ž
            '\u{2018}' => 0x91, // '
            '\u{2019}' => 0x92, // '
            '\u{201C}' => 0x93, // "
            '\u{201D}' => 0x94, // "
            '\u{2022}' => 0x95, // •
            '\u{2013}' => 0x96, // –
            '\u{2014}' => 0x97, // —
            '\u{2DC}' => 0x98,  // ˜
            '\u{2122}' => 0x99, // ™
            '\u{161}' => 0x9A,  // š
            '\u{203A}' => 0x9B, // ›
            '\u{153}' => 0x9C,  // œ
            '\u{17E}' => 0x9E,  // ž
            '\u{178}' => 0x9F,  // Ÿ
            _ => return Err(unencodable(&character.to_string())),
        };
        out.push(u8::try_from(code).expect("WinAnsi code fits u8"));
    }
    Ok(out)
}

/// Escapes bytes for a PDF literal string `(...)` in a content stream.
fn escape_pdf_literal(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    for &byte in bytes {
        match byte {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            0x0A => out.push_str("\\n"),
            0x0D => out.push_str("\\r"),
            0x09 => out.push_str("\\t"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            _ => out.push(byte as char),
        }
    }
    out
}

/// Escapes text for embedding into an HTML document.
fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    out
}

/// Formats one coordinate compactly for a content stream (no `f64` noise).
fn stamp_number(value: f64) -> String {
    if value.abs() < 0.0005 {
        return String::from("0");
    }
    let rounded = format!("{value:.3}");
    rounded.trim_end_matches(['0', '.']).to_string()
}

// ---------- M7 page geometry & stamping ----------

/// Reads one number operand accepting both `Integer` and `Real`.
fn object_number(object: &Object) -> Option<f64> {
    match object {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(*value as f64),
        _ => None,
    }
}

/// Reads the effective media box: the nearest `/MediaBox` on the page or
/// its `/Parent` chain (later nodes override ancestors, so walking stops at
/// the first hit). A box may be an indirect reference.
fn effective_media_box(
    doc: &Document,
    page_id: ObjectId,
    page_number: u32,
) -> Result<[f64; 4], AppError> {
    let mut cursor = Some(page_id);
    for _ in 0..256 {
        let Some(id) = cursor else { break };
        let Ok(dict) = doc.get_dictionary(id) else {
            break;
        };
        if let Ok(box_object) = dict.get(b"MediaBox") {
            let direct = match box_object {
                Object::Reference(reference) => doc.get_object(*reference).map_err(|_| {
                    AppError::new(
                        AppErrorCode::InvalidInput,
                        format!("page {page_number}: /MediaBox reference is unreachable"),
                    )
                })?,
                other => other,
            };
            let values = match direct {
                Object::Array(items) => items,
                _ => {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        format!("page {page_number}: /MediaBox is not an array"),
                    ));
                }
            };
            if values.len() != 4 {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("page {page_number}: /MediaBox must hold exactly four numbers"),
                ));
            }
            let mut box_values = [0.0_f64; 4];
            for (index, item) in values.iter().enumerate() {
                box_values[index] = object_number(item).ok_or_else(|| {
                    AppError::new(
                        AppErrorCode::InvalidInput,
                        format!("page {page_number}: /MediaBox holds a non-numeric entry"),
                    )
                })?;
            }
            return Ok(box_values);
        }
        cursor = dict
            .get(b"Parent")
            .ok()
            .and_then(|parent| parent.as_reference().ok());
    }
    Err(AppError::new(
        AppErrorCode::InvalidInput,
        format!("page {page_number}: no /MediaBox was found (broken page tree)"),
    ))
}

/// Page-space geometry for one visually-positioned stamp.
struct StampGeometry {
    /// `(cos θ, sin θ)` of the page-space stamp rotation (degrees CCW,
    /// including the page's `/Rotate` compensation).
    theta: (f64, f64),
    /// Anchor-centre point in page space.
    center: (f64, f64),
    /// Visual (displayed) page width — base for image scaling.
    display_width: f64,
}

/// Translates a *visual* anchor (what the user sees on the displayed page —
/// `StampAnchor` fractions inset by `margin_pt`) and a *visual* rotation
/// (CCW, as displayed) into page space, compensating for `/Rotate`.
/// Verified against /Rotate 0, 90, 180: "bottom center" of a `/Rotate 90`
/// page lands on the page-space right edge, upright text stays upright.
fn stamp_geometry(
    doc: &Document,
    page_id: ObjectId,
    page_number: u32,
    anchor: StampAnchor,
    margin_pt: f64,
    visual_degrees: f64,
) -> Result<StampGeometry, AppError> {
    let media = effective_media_box(doc, page_id, page_number)?;
    let width = media[2] - media[0];
    let height = media[3] - media[1];
    if !(width > 0.0 && height > 0.0) || !width.is_finite() || !height.is_finite() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("page {page_number}: invalid page size (media box)"),
        ));
    }
    let rotation = normalize_rotation(effective_rotation(doc, page_id));
    let (display_width, display_height) = if rotation % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    };
    let (fx, fy) = anchor.fractions();
    let mut offset = (0.0_f64, 0.0_f64);
    if fx != 0 {
        offset.0 = f64::from(fx) * (display_width / 2.0 - margin_pt).max(0.0);
    }
    if fy != 0 {
        offset.1 = f64::from(fy) * (display_height / 2.0 - margin_pt).max(0.0);
    }
    // The viewer rotates the page clockwise by R for display; invert that
    // rotation (CCW by R, radians) to place the point in page space.
    let radians = f64::from(rotation) * (std::f64::consts::PI / 180.0);
    let (cos_r, sin_r) = (radians.cos(), radians.sin());
    let center = (
        media[0] + width / 2.0 + (offset.0 * cos_r - offset.1 * sin_r),
        media[1] + height / 2.0 + (offset.0 * sin_r + offset.1 * cos_r),
    );
    // A stamp that must appear at visual angle θ_u is drawn at page-space
    // angle R + θ_u (both CCW). At /Rotate 90, upright text runs along page
    // +y, which displays bottom-to-top → left-to-right: upright. ✓
    let theta_deg = f64::from(rotation) + visual_degrees;
    let theta_rad = theta_deg * (std::f64::consts::PI / 180.0);
    Ok(StampGeometry {
        theta: (theta_rad.cos(), theta_rad.sin()),
        center,
        display_width,
    })
}

/// Content-stream operators drawing one text stamp (`q … BT … ET Q`), with
/// opacity and fill colour applied through the shared ExtGState. The glyph
/// box centre is pulled onto the anchor point (baseline shift ≈ 0.35 em;
/// width via the 0.55 em/char Helvetica estimate — see PLAN limitations).
fn text_stamp_ops(
    geometry: &StampGeometry,
    text: &[u8],
    color: StampColor,
    font_size: f64,
) -> String {
    let (cos, sin) = geometry.theta;
    let (red, green, blue) = color.components();
    // Helvetica average advance ≈ 0.55 em (documented approximation; real
    // widths vary per glyph — centering can be off by a few percent).
    let width_estimate = 0.55 * font_size * text.len() as f64;
    let baseline_shift = 0.35 * font_size;
    let e = geometry.center.0 - cos * width_estimate / 2.0 + sin * baseline_shift;
    let f = geometry.center.1 - sin * width_estimate / 2.0 - cos * baseline_shift;
    format!(
        "q /{} gs {} {} {} rg BT /{} {} Tf {} {} {} {} {} {} Tm ({}) Tj ET Q\n",
        String::from_utf8_lossy(STAMP_GS_RES),
        stamp_number(red),
        stamp_number(green),
        stamp_number(blue),
        String::from_utf8_lossy(STAMP_FONT_RES),
        stamp_number(font_size),
        stamp_number(cos),
        stamp_number(sin),
        stamp_number(-sin),
        stamp_number(cos),
        stamp_number(e),
        stamp_number(f),
        escape_pdf_literal(text),
    )
}

/// Content-stream operators drawing one image stamp: the unit square scaled
/// to `draw_width` × `draw_height` page points, rotated by the stamp angle,
/// centred on the anchor point (`q … cm … Do Q`).
fn image_stamp_ops(geometry: &StampGeometry, draw_width: f64, draw_height: f64) -> String {
    let (cos, sin) = geometry.theta;
    let a = draw_width * cos;
    let b = draw_width * sin;
    let c = -draw_height * sin;
    let d = draw_height * cos;
    let e = geometry.center.0 - (a + c) / 2.0;
    let f = geometry.center.1 - (b + d) / 2.0;
    format!(
        "q /{} gs {} {} {} {} {} {} cm /{} Do Q\n",
        String::from_utf8_lossy(STAMP_GS_RES),
        stamp_number(a),
        stamp_number(b),
        stamp_number(c),
        stamp_number(d),
        stamp_number(e),
        stamp_number(f),
        String::from_utf8_lossy(STAMP_XOBJ_RES),
    )
}

/// Ensures the page's `/Resources` dictionary holds sub-dictionary `key`
/// (creating it when missing) and sets `entry` under `name` inside it.
/// Direct and indirect chains are both handled: `Resources` may live on the
/// page or as an indirect object, and the sub-dictionary may be direct
/// (nested one more level) or its own object — entries land in the real
/// sub-dictionary either way, never on enclosing dictionaries.
fn stamp_resources(
    doc: &mut Document,
    page_id: ObjectId,
    key: &[u8],
    name: &[u8],
    entry: Object,
) -> Result<(), AppError> {
    let malformed = |reason: &str| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("page object ({page_id:?}) has malformed resources: {reason}"),
        )
    };

    // 1. Ensure the page carries a `/Resources` entry, and learn whether it
    //    is direct (embedded in the page object) or an indirect reference.
    let resources_indirect: Option<ObjectId> = {
        let page = doc
            .get_object_mut(page_id)
            .map_err(|_| malformed("unreachable page object"))?
            .as_dict_mut()
            .map_err(|_| malformed("page object is not a dictionary"))?;
        match page.get_mut(b"Resources") {
            Ok(Object::Reference(id)) => Some(*id),
            Ok(Object::Dictionary(_)) => None,
            Ok(_) => return Err(malformed("/Resources is not a dictionary")),
            Err(_) => {
                page.set("Resources", Object::Dictionary(Dictionary::new()));
                None
            }
        }
    };

    // 2. Find (or create) the sub-dictionary; report where to mutate.
    enum Landing {
        /// Entry already set inline: the whole `Resources → key` chain is
        /// direct inside the object at the given id.
        Done,
        /// The sub-dictionary is an indirect object — set the entry there.
        Indirect(ObjectId),
    }
    let landing = if let Some(resources_id) = resources_indirect {
        let mut follow: Option<ObjectId> = None;
        {
            let dict = doc
                .get_object_mut(resources_id)
                .map_err(|_| malformed("indirect resources object is unreachable"))?
                .as_dict_mut()
                .map_err(|_| malformed("indirect resources object is not a dictionary"))?;
            match dict.get_mut(key) {
                Ok(Object::Dictionary(sub)) => {
                    sub.set(name, entry.clone());
                }
                Ok(Object::Reference(id)) => follow = Some(*id),
                Ok(_) => return Err(malformed("a sub-dictionary is not a dictionary")),
                Err(_) => {
                    dict.set(key, Object::Dictionary(Dictionary::new()));
                    dict.get_mut(key)
                        .map_err(|_| malformed("sub-dictionary vanished"))?
                        .as_dict_mut()
                        .map_err(|_| malformed("created sub-dictionary is not a dictionary"))?
                        .set(name, entry.clone());
                }
            }
        }
        match follow {
            Some(id) => Landing::Indirect(id),
            None => Landing::Done,
        }
    } else {
        let mut follow: Option<ObjectId> = None;
        {
            let page = doc
                .get_object_mut(page_id)
                .map_err(|_| malformed("unreachable page object"))?
                .as_dict_mut()
                .map_err(|_| malformed("page object is not a dictionary"))?;
            let resources = page
                .get_mut(b"Resources")
                .map_err(|_| malformed("resources entry vanished"))?
                .as_dict_mut()
                .map_err(|_| malformed("/Resources is not a dictionary"))?;
            match resources.get_mut(key) {
                Ok(Object::Dictionary(sub)) => {
                    sub.set(name, entry.clone());
                }
                Ok(Object::Reference(id)) => follow = Some(*id),
                Ok(_) => return Err(malformed("a sub-dictionary is not a dictionary")),
                Err(_) => {
                    resources.set(key, Object::Dictionary(Dictionary::new()));
                    resources
                        .get_mut(key)
                        .map_err(|_| malformed("sub-dictionary vanished"))?
                        .as_dict_mut()
                        .map_err(|_| malformed("created sub-dictionary is not a dictionary"))?
                        .set(name, entry.clone());
                }
            }
        }
        match follow {
            Some(id) => Landing::Indirect(id),
            None => Landing::Done,
        }
    };

    // 3. Indirect sub-dictionary: set the entry inside that object.
    if let Landing::Indirect(id) = landing {
        doc.get_object_mut(id)
            .map_err(|_| malformed("indirect sub-dictionary is unreachable"))?
            .as_dict_mut()
            .map_err(|_| malformed("indirect sub-dictionary is not a dictionary"))?
            .set(name, entry);
    }
    Ok(())
}

/// Replaces a page's `/Contents` with one fresh stream holding `body`,
/// dropping (at prune time) the original stream objects.
fn rewrite_page_content(
    doc: &mut Document,
    page_id: ObjectId,
    body: Vec<u8>,
) -> Result<(), AppError> {
    let content_id = doc.add_object(Stream::new(Dictionary::new(), body));
    let page = doc
        .get_object_mut(page_id)
        .map_err(|_| invalid_page(page_id, "unreachable page object"))?;
    let dict = page
        .as_dict_mut()
        .map_err(|_| invalid_page(page_id, "page object is not a dictionary"))?;
    dict.set("Contents", Object::Reference(content_id));
    Ok(())
}

/// Shared malformed-object error constructor (small, kept for honest
/// per-file messages instead of panics).
fn invalid_page(page_id: ObjectId, reason: &str) -> AppError {
    AppError::new(
        AppErrorCode::InvalidInput,
        format!("page object ({page_id:?}) is malformed: {reason}"),
    )
}

// ---------- M7 operation kernels (pure, testable; one file each) ----------

/// Outcome of one kernel: `(human label, page count of the produced file)`.
type KernelResult = Result<(String, u32), AppError>;

/// Range-validates the page-number / watermark numeric settings. Shared by
/// both stamping kernels so the honest limits live in exactly one place.
fn validate_stamp_ranges(
    font_size: i16,
    margin_pt: i16,
    scale_percent: i16,
    opacity_percent: i16,
    rotation_degrees: i16,
) -> Result<(), AppError> {
    let range = |name: &str, value: i16, min: i16, max: i16| {
        if !(min..=max).contains(&value) {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("{name} must be between {min} and {max}"),
            ));
        }
        Ok(())
    };
    range("font size", font_size, 6, 200)?;
    range("margin", margin_pt, 0, 300)?;
    range("watermark scale", scale_percent, 5, 300)?;
    range("watermark opacity", opacity_percent, 0, 100)?;
    range("watermark rotation", rotation_degrees, -180, 180)?;
    Ok(())
}

/// Edits the Info dictionary: existing fields (direct or indirect) are
/// carried over, selected fields replaced, and the dictionary re-attached
/// to the trailer as a fresh indirect object. Content is untouched.
fn op_metadata(document: &Document, edit: &MetaEdit, output_path: &Path) -> KernelResult {
    let mut doc = document.clone();
    let mut info = Dictionary::new();
    match doc.trailer.get(b"Info") {
        Ok(Object::Reference(id)) => {
            if let Ok(dict) = doc.get_object(*id).and_then(|object| object.as_dict()) {
                info = dict.clone();
            }
        }
        Ok(Object::Dictionary(dict)) => info = dict.clone(),
        _ => {}
    }

    let fields: [(&[u8], &Option<String>); 8] = [
        (b"Title", &edit.title),
        (b"Author", &edit.author),
        (b"Subject", &edit.subject),
        (b"Keywords", &edit.keywords),
        (b"Creator", &edit.creator),
        (b"Producer", &edit.producer),
        (b"CreationDate", &edit.creation_date),
        (b"ModDate", &edit.modification_date),
    ];
    let mut changed = 0usize;
    for (key, value) in fields {
        if let Some(text) = value {
            info.set(key, Object::string_literal(encode_pdf_text(text)));
            changed += 1;
        }
    }
    let info_id = doc.add_object(info);
    doc.trailer.set("Info", Object::Reference(info_id));
    doc.prune_objects();

    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;
    let plural = if changed == 1 { "field" } else { "fields" };
    Ok((format!("metadata updated ({changed} {plural})"), page_count))
}

/// Validates the Metadata edit against PDF date syntax and length caps.
fn validate_meta_edit(edit: &MetaEdit) -> Result<(), AppError> {
    if edit.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "no metadata fields were provided",
        ));
    }
    if let Some(date) = &edit.creation_date {
        validate_pdf_date(date)?;
    }
    if let Some(date) = &edit.modification_date {
        validate_pdf_date(date)?;
    }
    let values = [
        (&edit.title, "title"),
        (&edit.author, "author"),
        (&edit.subject, "subject"),
        (&edit.keywords, "keywords"),
        (&edit.creator, "creator"),
        (&edit.producer, "producer"),
        (&edit.creation_date, "creation date"),
        (&edit.modification_date, "modification date"),
    ];
    for (value, label) in values {
        let too_long = value
            .as_ref()
            .is_some_and(|text| text.chars().count() > 4000);
        if too_long {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("{label} is longer than the PDF allows (4000 characters)"),
            ));
        }
    }
    Ok(())
}

/// Extracts the native text layer to staging as `.txt` or minimal valid
/// escaped `.html`. Honest by construction: per-page separators, explicit
/// markers for pages without text, never OCR.
fn op_convert(
    document: &Document,
    format: ConvertFormat,
    output_path: &Path,
    cancel: &AtomicBool,
) -> KernelResult {
    let pages = document.get_pages();
    let total = pages.len() as u32;

    let mut sections: Vec<(u32, Result<String, String>)> = Vec::new();
    let mut byte_budget = 0usize;
    for &number in pages.keys() {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        // `extract_text_chunks_*` returns decoded *fragments* (several per
        // page, zero for a page without text). Concatenate them; an `Err`
        // fragment means the page could not be decompressed within the limit.
        let mut page_text = String::new();
        let mut page_error: Option<lopdf::Error> = None;
        for chunk in document.extract_text_chunks_with_limit(&[number], PAGE_DECOMPRESS_LIMIT) {
            match chunk {
                Ok(fragment) => page_text.push_str(&fragment),
                Err(error) => {
                    page_error = Some(error);
                    break;
                }
            }
        }
        let value = match page_error {
            Some(error) => Err(format!(
                "page {number}: text could not be extracted ({error})"
            )),
            None if page_text.trim().is_empty() => Err(String::new()),
            None => {
                byte_budget += page_text.len();
                if byte_budget > TEXT_OUTPUT_LIMIT {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        format!(
                            "extracted text exceeds the {} MB safety limit",
                            TEXT_OUTPUT_LIMIT / 1024 / 1024
                        ),
                    ));
                }
                Ok(page_text)
            }
        };
        sections.push((number, value));
    }

    let pages_with_text = sections
        .iter()
        .filter(|(_, value)| matches!(value, Ok(text) if !text.is_empty()))
        .count();
    let unreadable = sections
        .iter()
        .filter(|(_, value)| matches!(value, Err(note) if !note.is_empty()))
        .count();
    let empty_readable = sections.len() - pages_with_text - unreadable;

    let empty_note = "No extractable text on this page — likely a scanned image. OmniTools does not perform OCR.";

    let bytes: Vec<u8> = match format {
        ConvertFormat::Text => {
            let mut out = String::new();
            for (number, value) in &sections {
                if *number > 1 {
                    out.push('\n');
                }
                out.push_str(&format!("--- Page {number} of {total} ---\n"));
                match value {
                    Ok(text) => {
                        out.push_str(text.trim_end());
                        out.push('\n');
                    }
                    Err(note) if note.is_empty() => {
                        out.push_str(&format!("({empty_note})\n"));
                    }
                    Err(note) => {
                        out.push_str(&format!("({note})\n"));
                    }
                }
            }
            out.into_bytes()
        }
        ConvertFormat::Html => {
            let title = output_path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("document");
            let mut out = String::new();
            out.push_str("<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n");
            out.push_str("<meta charset=\"utf-8\">\n");
            out.push_str(&format!("<title>{}</title>\n", escape_html(title)));
            out.push_str("<style>body{font-family:sans-serif;max-width:80ch;margin:2rem auto;padding:0 1rem}pre{white-space:pre-wrap}h2{font-size:1rem;border-bottom:1px solid #ddd}.dim{color:#666;font-style:italic}</style>\n");
            out.push_str("</head>\n<body>\n");
            out.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));
            for (number, value) in &sections {
                out.push_str(&format!(
                    "<section id=\"page-{number}\"><h2>Page {number} of {total}</h2>\n"
                ));
                match value {
                    Ok(text) => {
                        out.push_str(&format!("<pre>{}</pre>\n", escape_html(text.trim_end())));
                    }
                    Err(note) if note.is_empty() => {
                        out.push_str(&format!(
                            "<p class=\"dim\">{}</p>\n",
                            escape_html(empty_note)
                        ));
                    }
                    Err(note) => {
                        out.push_str(&format!("<p class=\"dim\">{}</p>\n", escape_html(note)));
                    }
                }
                out.push_str("</section>\n");
            }
            out.push_str("<p class=\"dim\">Generated by OmniTools — native PDF text layer only. Scanned image pages are not OCR'd.</p>\n");
            out.push_str("</body>\n</html>\n");
            out.into_bytes()
        }
    };

    write_bytes_file(output_path, &bytes)?;
    let format_word = match format {
        ConvertFormat::Text => "text",
        ConvertFormat::Html => "HTML",
    };
    let note = if empty_readable + unreadable > 0 {
        format!(" — {pages_with_text}/{total} pages had text (scanned pages are not OCR'd)")
    } else {
        String::new()
    };
    Ok((
        format!("{format_word} extracted ({pages_with_text}/{total} pages){note}"),
        total,
    ))
}

/// Encrypts with AES-256 (PDF 2.0, revision 6): random 32-byte file
/// encryption key from the OS CSPRNG, fresh trailer `/ID`, permission bits
/// from the three toggles. Passwords appear only in this call's arguments.
fn op_protect(document: &Document, options: &ProtectOptions, output_path: &Path) -> KernelResult {
    if options.password.is_empty() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "an open (user) password is required to protect this document",
        ));
    }
    if document.is_encrypted() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "this document is already encrypted",
        ));
    }
    let mut doc = document.clone();
    if !doc.trailer.has(b"ID") {
        let id_hex = random_hex(16);
        let id = Object::string_literal(id_hex.as_bytes().to_vec());
        doc.trailer.set("ID", Object::Array(vec![id.clone(), id]));
    }

    // PDF 2.0: when no owner password is given the user password takes the
    // owner role, so permission restrictions cannot be bypassed by an empty
    // owner password submission.
    let owner_password = if options.owner_password.is_empty() {
        options.password.as_str()
    } else {
        options.owner_password.as_str()
    };
    let mut permissions = Permissions::empty();
    if options.allow_print {
        permissions |= Permissions::PRINTABLE;
        permissions |= Permissions::PRINTABLE_IN_HIGH_QUALITY;
    }
    if options.allow_copy {
        permissions |= Permissions::COPYABLE;
        permissions |= Permissions::COPYABLE_FOR_ACCESSIBILITY;
    }
    if options.allow_modify {
        permissions |= Permissions::MODIFIABLE;
        permissions |= Permissions::ANNOTABLE;
        permissions |= Permissions::FILLABLE;
        permissions |= Permissions::ASSEMBLABLE;
    }

    let mut file_encryption_key = [0_u8; 32];
    rand::rng().fill(&mut file_encryption_key);
    let version = EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(
            b"StdCF".to_vec(),
            Arc::new(Aes256CryptFilter) as Arc<dyn CryptFilter>,
        )]),
        file_encryption_key: &file_encryption_key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password,
        user_password: options.password.as_str(),
        permissions,
    };
    let state = EncryptionState::try_from(version).map_err(|error| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("encryption setup failed: {error}"),
        )
    })?;
    doc.encrypt(&state).map_err(|error| {
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("encryption failed: {error}"),
        )
    })?;

    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;

    // Verify the staged output actually opens under the user password and
    // that the saved file no longer declares encryption after decrypting.
    let reloaded = Document::load_with_options(output_path, LoadOptions::with_password(options.password.as_str()))
        .map_err(|error| {
            let _ = std::fs::remove_file(output_path);
            AppError::new(
                AppErrorCode::InvalidInput,
                format!("protection could not be verified on the staged output ({error}); the output was discarded"),
            )
        })?;
    if reloaded.is_encrypted() || reloaded.get_pages().len() as u32 != page_count {
        let _ = std::fs::remove_file(output_path);
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "protection could not be verified on the staged output; the output was discarded",
        ));
    }
    Ok(("AES-256 protected".to_string(), page_count))
}

/// Loads an encrypted document with the *user-provided* password and returns
/// it fully decrypted (lopdf strips `/Encrypt` on an authenticated load, so
/// a plain save writes plaintext). This is the authorized-unlock path: the
/// password must match the user or owner password — there is no guessing.
/// The password appears in no error message.
fn unlock_document(source_path: &Path, password: &str) -> Result<Document, AppError> {
    let metadata =
        Document::load_metadata(source_path).map_err(|error| map_load_error(source_path, error))?;
    if !metadata.encrypted {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: this document is not password-protected",
                source_path.display()
            ),
        ));
    }
    let options = LoadOptions::with_password(password);
    Document::load_with_options(source_path, options).map_err(|error| {
        if matches!(
            error,
            lopdf::Error::InvalidPassword | lopdf::Error::Decryption(_)
        ) {
            AppError::new(
                AppErrorCode::InvalidInput,
                "incorrect password — the document could not be unlocked",
            )
        } else {
            map_load_error(source_path, error)
        }
    })
}

/// Removes encryption with the correct password and stages the decrypted
/// copy. The source file is only ever read.
fn op_unlock(source_path: &Path, password: &str, output_path: &Path) -> KernelResult {
    let mut doc = unlock_document(source_path, password)?;
    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;
    // Verify the staged copy opens with no password at all.
    let reloaded = Document::load(output_path).map_err(|error| {
        let _ = std::fs::remove_file(output_path);
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("the unlocked copy could not be verified ({error}); the output was discarded"),
        )
    })?;
    if reloaded.is_encrypted() {
        let _ = std::fs::remove_file(output_path);
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the unlocked copy still requires a password; the output was discarded",
        ));
    }
    Ok(("unlocked".to_string(), page_count))
}

/// Stamps visual page numbers (format tokens `{n}` and `{total}`, starting
/// at `start`) onto every page, handling `/Rotate` compensation and missing
/// resource dictionaries.
fn op_page_numbers(
    document: &Document,
    options: &PageNumbersOptions,
    output_path: &Path,
    cancel: &AtomicBool,
) -> KernelResult {
    if !options.format.contains("{n}") {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the page-number format must contain the {n} token",
        ));
    }
    // Watermark-family limits minus the watermark-only ones (no scale,
    // opacity or rotation controls for page numbers).
    validate_stamp_ranges(options.font_size, options.margin_pt, 100, 100, 0)?;

    let start: u32 = options.start.max(1);
    let doc_pages = document.get_pages();
    let count = doc_pages.len() as u32;
    if start.checked_add(count.saturating_sub(1)).is_none() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("starting number {start} plus {count} pages overflows the page counter"),
        ));
    }

    let mut doc = document.clone();
    let mut font_dictionary = Dictionary::new();
    font_dictionary.set("Type", Object::Name(b"Font".to_vec()));
    font_dictionary.set("Subtype", Object::Name(b"Type1".to_vec()));
    font_dictionary.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    font_dictionary.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let font_id = doc.add_object(font_dictionary);
    let mut gs_dictionary = Dictionary::new();
    gs_dictionary.set("ca", Object::Real(1.0));
    let gs_id = doc.add_object(gs_dictionary);

    for (&number, &page_id) in &doc_pages {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        let rendered = options
            .format
            .replace("{n}", &format!("{}", start + number - 1))
            .replace("{total}", &format!("{count}"));
        let encoded = encode_winansi(&rendered)?;
        let geometry = stamp_geometry(
            &doc,
            page_id,
            number,
            options.position,
            f64::from(options.margin_pt),
            0.0,
        )?;
        let ops = text_stamp_ops(
            &geometry,
            &encoded,
            StampColor::Black,
            f64::from(options.font_size),
        );

        stamp_resources(
            &mut doc,
            page_id,
            b"Font",
            STAMP_FONT_RES,
            Object::Reference(font_id),
        )?;
        stamp_resources(
            &mut doc,
            page_id,
            b"ExtGState",
            STAMP_GS_RES,
            Object::Reference(gs_id),
        )?;
        let existing = doc
            .get_page_content_with_limit(page_id, PAGE_DECOMPRESS_LIMIT)
            .map_err(|error| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    format!(
                        "page {number}: page content exceeds the safe decompression limit ({error})"
                    ),
                )
            })?;
        let mut body = existing;
        if !body.ends_with(b"\n") {
            body.push(b'\n');
        }
        body.extend_from_slice(ops.as_bytes());
        rewrite_page_content(&mut doc, page_id, body)?;
    }
    doc.prune_objects();
    doc.compress();

    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;
    Ok(("page numbers added".to_string(), page_count))
}

/// Stamps a text or image watermark *under* every page's content (prepend —
/// page content renders on top of the watermark). Handles `/Rotate`,
/// missing resource dictionaries, opacity (`/ExtGState ca`), and keeps the
/// image aspect ratio. One font, one graphics state and one image XObject
/// are added as shared indirect objects — no per-page duplication.
fn op_watermark(
    document: &Document,
    options: &WatermarkOptions,
    output_path: &Path,
    cancel: &AtomicBool,
) -> KernelResult {
    validate_stamp_ranges(
        options.font_size,
        options.margin_pt,
        options.scale_percent,
        options.opacity_percent,
        options.rotation_degrees,
    )?;
    let opacity = f64::from(options.opacity_percent.clamp(0, 100)) / 100.0;

    let mut doc = document.clone();

    // Resolve the stamp payload once (page-independent).
    let text_payload: Option<Vec<u8>> = match options.kind {
        WatermarkKind::Text => {
            if options.text.trim().is_empty() {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "the watermark text is empty",
                ));
            }
            Some(encode_winansi(options.text.trim())?)
        }
        WatermarkKind::Image => None,
    };
    let image_payload: Option<(ObjectId, f64)> = match options.kind {
        WatermarkKind::Text => None,
        WatermarkKind::Image => {
            let trimmed = options.image_path.trim();
            if trimmed.is_empty() {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "no watermark image was provided",
                ));
            }
            let image_path = PathBuf::from(trimmed);
            validate_read_path(&image_path)?;
            let buffer = std::fs::read(&image_path)
                .map_err(|error| AppError::from_io_with_path(&error, &image_path))?;
            let stream = xobject::image_from(buffer).map_err(|error| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("the watermark image could not be embedded ({error})"),
                )
            })?;
            let width = stream
                .dict
                .get(b"Width")
                .ok()
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(0);
            let height = stream
                .dict
                .get(b"Height")
                .ok()
                .and_then(|object| object.as_i64().ok())
                .unwrap_or(0);
            if width <= 0 || height <= 0 {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "the watermark image has invalid dimensions",
                ));
            }
            let xobject_id = doc.add_object(stream);
            Some((xobject_id, height as f64 / width as f64))
        }
    };

    let mut font_dictionary = Dictionary::new();
    font_dictionary.set("Type", Object::Name(b"Font".to_vec()));
    font_dictionary.set("Subtype", Object::Name(b"Type1".to_vec()));
    font_dictionary.set("BaseFont", Object::Name(b"Helvetica".to_vec()));
    font_dictionary.set("Encoding", Object::Name(b"WinAnsiEncoding".to_vec()));
    let font_id = doc.add_object(font_dictionary);
    let mut gs_dictionary = Dictionary::new();
    gs_dictionary.set("ca", Object::Real(opacity as f32));
    let gs_id = doc.add_object(gs_dictionary);

    let pages = doc.get_pages();
    for (&number, &page_id) in &pages {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        let geometry = stamp_geometry(
            &doc,
            page_id,
            number,
            options.position,
            f64::from(options.margin_pt),
            f64::from(options.rotation_degrees),
        )?;
        let ops = match &text_payload {
            Some(encoded) => text_stamp_ops(
                &geometry,
                encoded,
                options.color,
                f64::from(options.font_size.max(4)),
            ),
            None => {
                let (_, aspect) =
                    image_payload.expect("watermark resolves to exactly one payload kind");
                let draw_width = geometry.display_width * f64::from(options.scale_percent) / 100.0;
                image_stamp_ops(&geometry, draw_width, draw_width * aspect)
            }
        };

        if let Some((xobject_id, _)) = image_payload {
            stamp_resources(
                &mut doc,
                page_id,
                b"XObject",
                STAMP_XOBJ_RES,
                Object::Reference(xobject_id),
            )?;
        }
        stamp_resources(
            &mut doc,
            page_id,
            b"Font",
            STAMP_FONT_RES,
            Object::Reference(font_id),
        )?;
        stamp_resources(
            &mut doc,
            page_id,
            b"ExtGState",
            STAMP_GS_RES,
            Object::Reference(gs_id),
        )?;
        let existing = doc
            .get_page_content_with_limit(page_id, PAGE_DECOMPRESS_LIMIT)
            .map_err(|error| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    format!(
                        "page {number}: page content exceeds the safe decompression limit ({error})"
                    ),
                )
            })?;
        // Prepend: the watermark draws first, page content renders on top.
        let mut body = Vec::with_capacity(existing.len() + ops.len() + 1);
        body.extend_from_slice(ops.trim_end_matches('\n').as_bytes());
        body.push(b'\n');
        body.extend_from_slice(&existing);
        rewrite_page_content(&mut doc, page_id, body)?;
    }
    doc.prune_objects();
    doc.compress();

    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;
    Ok(("watermark applied".to_string(), page_count))
}

/// Formats a byte count for human labels ("2.4 MB", "310 KB").
fn format_bytes(value: u64) -> String {
    if value >= 1024 * 1024 {
        format!("{:.1} MB", value as f64 / (1024.0 * 1024.0))
    } else if value >= 1024 {
        format!("{:.1} KB", value as f64 / 1024.0)
    } else {
        format!("{value} B")
    }
}

/// Concatenated extractable text of every page (`None` when any page is
/// unreadable — then the compress verification compares page counts only).
fn document_text(document: &Document) -> Option<Vec<u8>> {
    let page_numbers: Vec<u32> = document.get_pages().keys().copied().collect();
    let mut out = Vec::new();
    for chunk in document.extract_text_chunks_with_limit(&page_numbers, PAGE_DECOMPRESS_LIMIT) {
        out.extend_from_slice(chunk.ok()?.as_bytes());
    }
    Some(out)
}

/// Structural compression only: prune unreachable objects, renumber, zlib
/// streams, and save with object + xref streams. No image downsampling is
/// attempted (deferred to the pdfium evaluation); the real before/after
/// sizes are reported honestly — including "no savings" and "grew".
fn op_compress(document: &Document, source_path: &Path, output_path: &Path) -> KernelResult {
    let before = std::fs::metadata(source_path)
        .map(|meta| meta.len())
        .map_err(|error| AppError::from_io_with_path(&error, source_path))?;

    // Text snapshot for the post-save verification (page counts are checked
    // unconditionally; text only when it extracted fully both times).
    let pre_text = document_text(document);

    let mut doc = document.clone();
    doc.prune_objects();
    doc.renumber_objects();
    doc.compress();
    let page_count = doc.get_pages().len() as u32;

    {
        let mut file = std::fs::File::create(output_path)
            .map_err(|error| AppError::from_io_with_path(&error, output_path))?;
        doc.save_with_options(
            &mut file,
            SaveOptions {
                use_object_streams: true,
                use_xref_streams: true,
                ..Default::default()
            },
        )
        .map_err(|error| {
            AppError::new(
                AppErrorCode::Io,
                format!("failed to write {}: {error}", output_path.display()),
            )
        })?;
    }
    let after = std::fs::metadata(output_path)
        .map(|meta| meta.len())
        .map_err(|error| AppError::from_io_with_path(&error, output_path))?;

    // Verify the saved document still holds every page and the same text.
    let reloaded = Document::load(output_path).map_err(|error| {
        let _ = std::fs::remove_file(output_path);
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("the compressed copy could not be re-read ({error}); the output was discarded"),
        )
    })?;
    if reloaded.get_pages().len() as u32 != page_count {
        let _ = std::fs::remove_file(output_path);
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the compressed copy lost pages; the output was discarded",
        ));
    }
    if let Some(pre) = &pre_text {
        match document_text(&reloaded) {
            Some(post) if post == *pre => {}
            _ => {
                let _ = std::fs::remove_file(output_path);
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    "the compressed copy changed the extractable text; the output was discarded",
                ));
            }
        }
    }

    let label = if before == 0 || after == before {
        "compressed: no size change".to_string()
    } else if after < before {
        let percent = (100.0 * (before - after) as f64 / before as f64).round() as u64;
        format!(
            "compressed: {percent}% smaller ({} → {})",
            format_bytes(before),
            format_bytes(after)
        )
    } else {
        let percent = (100.0 * (after - before) as f64 / before as f64).round() as u64;
        format!(
            "compressed: {percent}% larger — no structural savings ({} → {})",
            format_bytes(before),
            format_bytes(after)
        )
    };
    Ok((label, page_count))
}

/// Experimental repair, copy-first: lenient load (which may already correct
/// xref offsets), then — for a harder failure — a forced cross-reference
/// rebuild. The output is always a fresh staged copy; the source is only
/// read. Honest note in the label: clean loads state no repair was needed.
fn op_repair(source_path: &Path, output_path: &Path, cancel: &AtomicBool) -> KernelResult {
    let note;
    let doc = match Document::load(source_path) {
        Ok(doc) => {
            note = match doc.xref_recovery {
                Some(XrefRecovery::OffsetCorrected) => "corrected cross-reference offsets",
                Some(XrefRecovery::Reconstructed) => "reconstructed cross-reference table",
                _ => "document loaded cleanly (verified copy, no repair needed)",
            };
            doc
        }
        Err(_first_error) => {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
            }
            note = "forced cross-reference reconstruction";
            let options = LoadOptions {
                force_reconstruct: true,
                ..Default::default()
            };
            match Document::load_with_options(source_path, options) {
                Ok(doc) => doc,
                Err(second_error) => {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        format!(
                            "repair failed — both a lenient load and a forced reconstruction could not read this file ({second_error})"
                        ),
                    ));
                }
            }
        }
    };

    // Canonical, clean rewrite of whatever could be read.
    let mut doc = doc;
    doc.prune_objects();
    doc.renumber_objects();
    let page_count = doc.get_pages().len() as u32;
    write_document(&mut doc, output_path)?;

    // Verify the copy reloads (any serialization problem is disclosed).
    let reloaded = Document::load(output_path).map_err(|error| {
        let _ = std::fs::remove_file(output_path);
        AppError::new(
            AppErrorCode::InvalidInput,
            format!("the repaired copy could not be re-read ({error}); the output was discarded"),
        )
    })?;
    if reloaded.get_pages().len() as u32 != page_count {
        let _ = std::fs::remove_file(output_path);
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "the repaired copy lost pages; the output was discarded",
        ));
    }
    Ok((
        format!("experimental repair ({note}, {page_count} pages)"),
        page_count,
    ))
}

// ---------- M7 metadata inspector (frontend read view) ----------

/// Read-only metadata snapshot returned by `pdf_read_metadata`. `encrypted`
/// only reflects the declared `/Encrypt` entry — the standard fields come
/// through only when the document is readable without a password. Custom
/// Info entries and the `Trapped` field are not carried (disclosed in PLAN).
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PdfMetadataView {
    pub page_count: u32,
    pub encrypted: bool,
    pub version: String,
    pub title: Option<String>,
    pub author: Option<String>,
    pub subject: Option<String>,
    pub keywords: Option<String>,
    pub creator: Option<String>,
    pub producer: Option<String>,
    pub creation_date: Option<String>,
    pub modification_date: Option<String>,
}

/// Loads a document's metadata (read-only). Encrypted documents return a
/// populated `encrypted` flag with narrative fields possibly empty — the
/// inspector displays that honestly instead of erroring.
pub fn read_metadata(path: &Path) -> Result<PdfMetadataView, AppError> {
    let meta = Document::load_metadata(path).map_err(|error| map_load_error(path, error))?;
    Ok(PdfMetadataView {
        page_count: meta.page_count,
        encrypted: meta.encrypted,
        version: meta.version,
        title: meta.title,
        author: meta.author,
        subject: meta.subject,
        keywords: meta.keywords,
        creator: meta.creator,
        producer: meta.producer,
        creation_date: meta.creation_date,
        modification_date: meta.modification_date,
    })
}

// ---------- per-file operation runner ----------

/// One batch job: the input file and its pre-assigned unique stem suffix.
/// Workers process distinct inputs, so same-stem inputs can therefore never
/// race on the same output path.
#[derive(Debug, Clone)]
pub struct PdfJob {
    pub path: PathBuf,
    pub suffix: String,
}

/// Per-file lifecycle hooks — used by the command layer for progress events
/// and by tests to observe scheduling and inject cancellation.
pub type StartedHook = Arc<dyn Fn(usize, &Path) + Send + Sync>;
pub type FinishedHook = Arc<dyn Fn(usize, &Path, &PdfOutcome) + Send + Sync>;

pub struct PdfHooks {
    pub on_started: StartedHook,
    pub on_finished: FinishedHook,
}

impl PdfHooks {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn quiet() -> Self {
        Self {
            on_started: Arc::new(|_, _| {}),
            on_finished: Arc::new(|_, _, _| {}),
        }
    }
}

fn completed_from_parts(path: &Path, outputs: Vec<(PathBuf, String, u32)>) -> PdfOutcome {
    PdfOutcome::Completed {
        path: path.to_path_buf(),
        outputs: outputs
            .into_iter()
            .map(|(output_path, label, page_count)| OutputEntry {
                staged_file_id: next_staged_id(),
                output_path,
                label,
                page_count,
            })
            .collect(),
    }
}

/// Terminal outcome for a kernel error — a `Canceled` error code maps to the
/// canceled outcome, everything else to an honest per-file failure.
fn failed_or_canceled(path: &Path, error: AppError) -> PdfOutcome {
    if error.code == AppErrorCode::Canceled {
        PdfOutcome::Canceled {
            path: path.to_path_buf(),
        }
    } else {
        PdfOutcome::Failed {
            path: path.to_path_buf(),
            error,
        }
    }
}

/// Processes one file: load → apply the operation → stage the output(s).
/// Page-selection specs are parsed per file against its real page count, so
/// open-ended ranges (`8-`) close exactly at each document's last page.
/// Cancellation checkpoints sit before load and before each write.
/// Unlock and Repair load the file themselves and return before the shared
/// load (they must not hit `load_document`'s encrypted rejection).
fn run_one(job: &PdfJob, op: &PdfOp, output_dir: &Path, cancel: &AtomicBool) -> PdfOutcome {
    let path = &job.path;
    if let Err(error) = validate_read_path(path) {
        return PdfOutcome::Failed {
            path: path.clone(),
            error,
        };
    }
    if cancel.load(Ordering::Relaxed) {
        return PdfOutcome::Canceled { path: path.clone() };
    }

    let stem = format!(
        "{}{}",
        path.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("document"),
        job.suffix
    );

    // M7 ops that must load the document themselves: Unlock needs password-
    // aware loading (a shared load rejects encrypted files), Repair wants to
    // reach its own reconstruction path even when the standard load fails.
    if let PdfOp::Unlock { password } = op {
        if cancel.load(Ordering::Relaxed) {
            return PdfOutcome::Canceled { path: path.clone() };
        }
        let output_path = output_dir.join(format!("{stem}_unlocked.pdf"));
        return match op_unlock(path, password, &output_path) {
            Ok((label, page_count)) => {
                completed_from_parts(path, vec![(output_path, label, page_count)])
            }
            Err(error) => failed_or_canceled(path, error),
        };
    }
    if matches!(op, PdfOp::Repair) {
        if cancel.load(Ordering::Relaxed) {
            return PdfOutcome::Canceled { path: path.clone() };
        }
        let output_path = output_dir.join(format!("{stem}_repaired.pdf"));
        return match op_repair(path, &output_path, cancel) {
            Ok((label, page_count)) => {
                completed_from_parts(path, vec![(output_path, label, page_count)])
            }
            Err(error) => failed_or_canceled(path, error),
        };
    }

    let document = match load_document(path) {
        Ok(doc) => doc,
        Err(error) => {
            return PdfOutcome::Failed {
                path: path.clone(),
                error,
            };
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return PdfOutcome::Canceled { path: path.clone() };
    }

    let count = document.get_pages().len() as u32;
    let mut written: Vec<(PathBuf, String, u32)> = Vec::new();

    match op {
        PdfOp::Split {
            ranges,
            mode: SplitMode::Range,
        } => {
            let ranges = match parse_ranges(ranges, count) {
                Ok(ranges) => ranges,
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            for (start, end) in ranges {
                if cancel.load(Ordering::Relaxed) {
                    return PdfOutcome::Canceled { path: path.clone() };
                }
                let label = if start == end {
                    format!("page {start}")
                } else {
                    format!("pages {start}-{end}")
                };
                let keep = pages_from_ranges(&[(start, end)]);
                let mut subset = match subset_document(&document, &keep) {
                    Ok(subset) => subset,
                    Err(error) => {
                        return PdfOutcome::Failed {
                            path: path.clone(),
                            error,
                        };
                    }
                };
                let output_path = output_dir.join(format!(
                    "{stem}_{}.pdf",
                    if start == end {
                        format!("page-{start}")
                    } else {
                        format!("pages-{start}-{end}")
                    }
                ));
                if let Err(error) = write_document(&mut subset, &output_path) {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
                let page_count = subset.get_pages().len() as u32;
                written.push((output_path, label, page_count));
            }
            completed_from_parts(path, written)
        }
        PdfOp::Split {
            ranges,
            mode: SplitMode::Page,
        } => {
            let pages = match parse_ranges(ranges, count) {
                Ok(ranges) => pages_from_ranges(&ranges),
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            for page in pages {
                if cancel.load(Ordering::Relaxed) {
                    return PdfOutcome::Canceled { path: path.clone() };
                }
                let mut subset = match subset_document(&document, &[page]) {
                    Ok(subset) => subset,
                    Err(error) => {
                        return PdfOutcome::Failed {
                            path: path.clone(),
                            error,
                        };
                    }
                };
                let output_path = output_dir.join(format!("{stem}_page_{page}.pdf"));
                if let Err(error) = write_document(&mut subset, &output_path) {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
                written.push((output_path, format!("page {page}"), 1));
            }
            completed_from_parts(path, written)
        }
        PdfOp::Extract { pages } => {
            let keep = match parse_selection(pages, count) {
                Ok(keep) => keep,
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            if keep.is_empty() {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error: AppError::new(
                        AppErrorCode::InvalidInput,
                        "nothing to extract — no pages selected",
                    ),
                };
            }
            let mut subset = match subset_document(&document, &keep) {
                Ok(subset) => subset,
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            let output_path = output_dir.join(format!("{stem}_extract.pdf"));
            if let Err(error) = write_document(&mut subset, &output_path) {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error,
                };
            }
            let page_count = subset.get_pages().len() as u32;
            let label = summarize_pages(&keep);
            written.push((output_path, label, page_count));
            completed_from_parts(path, written)
        }
        PdfOp::Rotate { degrees, pages } => {
            let selected = match parse_selection(pages, count) {
                Ok(selected) => selected,
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            let mut rotated = document;
            let current = rotated.get_pages();
            for page in &selected {
                let page_id = match current.get(page) {
                    Some(id) => *id,
                    None => {
                        return PdfOutcome::Failed {
                            path: path.clone(),
                            error: AppError::new(
                                AppErrorCode::InvalidInput,
                                format!(
                                    "page {page} does not exist (this document has {count} pages)"
                                ),
                            ),
                        };
                    }
                };
                let effective = effective_rotation(&rotated, page_id);
                let new_rotation = normalize_rotation(effective + i64::from(*degrees));
                let malformed = AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("page {page} is malformed"),
                );
                let page_object = match rotated.get_object_mut(page_id) {
                    Ok(object) => object,
                    Err(_) => {
                        return PdfOutcome::Failed {
                            path: path.clone(),
                            error: malformed,
                        };
                    }
                };
                let dict = match page_object.as_dict_mut() {
                    Ok(dict) => dict,
                    Err(_) => {
                        return PdfOutcome::Failed {
                            path: path.clone(),
                            error: malformed,
                        };
                    }
                };
                dict.set("Rotate", new_rotation as i64);
            }
            let output_path = output_dir.join(format!("{stem}_rotated.pdf"));
            if let Err(error) = write_document(&mut rotated, &output_path) {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error,
                };
            }
            written.push((output_path, format!("rotated {degrees}°"), count));
            completed_from_parts(path, written)
        }
        PdfOp::Reorder { order } => {
            // Parsed per file: page counts differ across the batch.
            let order = match parse_order(order, count) {
                Ok(order) => order,
                Err(error) => {
                    return PdfOutcome::Failed {
                        path: path.clone(),
                        error,
                    };
                }
            };
            let mut reordered = document;
            if let Err(error) = rebuild_page_order(&mut reordered, &order) {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error,
                };
            }
            let output_path = output_dir.join(format!("{stem}_reordered.pdf"));
            if let Err(error) = write_document(&mut reordered, &output_path) {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error,
                };
            }
            written.push((output_path, "reordered".to_string(), order.len() as u32));
            completed_from_parts(path, written)
        }
        // ---------- M7 arms ----------
        // Everything below reuses `document` (loaded without a password);
        // Unlock and Repair already returned above.
        PdfOp::Metadata(edit) => {
            if let Err(error) = validate_meta_edit(edit) {
                return PdfOutcome::Failed {
                    path: path.clone(),
                    error,
                };
            }
            if cancel.load(Ordering::Relaxed) {
                return PdfOutcome::Canceled { path: path.clone() };
            }
            let output_path = output_dir.join(format!("{stem}_metadata.pdf"));
            match op_metadata(&document, edit, &output_path) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::Convert { format } => {
            let output_path = output_dir.join(format!("{stem}_text.{}", format.extension()));
            match op_convert(&document, *format, &output_path, cancel) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::Protect { options } => {
            let output_path = output_dir.join(format!("{stem}_protected.pdf"));
            match op_protect(&document, options, &output_path) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::PageNumbers(options) => {
            let output_path = output_dir.join(format!("{stem}_numbered.pdf"));
            match op_page_numbers(&document, options, &output_path, cancel) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::Watermark(options) => {
            let output_path = output_dir.join(format!("{stem}_watermarked.pdf"));
            match op_watermark(&document, options, &output_path, cancel) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::Compress => {
            if cancel.load(Ordering::Relaxed) {
                return PdfOutcome::Canceled { path: path.clone() };
            }
            let output_path = output_dir.join(format!("{stem}_compressed.pdf"));
            match op_compress(&document, path, &output_path) {
                Ok((label, page_count)) => {
                    written.push((output_path, label, page_count));
                    completed_from_parts(path, written)
                }
                Err(error) => failed_or_canceled(path, error),
            }
        }
        PdfOp::Unlock { .. } | PdfOp::Repair => {
            unreachable!("Unlock and Repair are dispatched before the shared load")
        }
    }
}

/// Resolves a page-selection spec: empty/whitespace means "all pages";
/// otherwise the spec parses against the document's real page count.
fn parse_selection(spec: &str, page_count: u32) -> Result<Vec<u32>, AppError> {
    if spec.trim().is_empty() {
        return Ok((1..=page_count).collect());
    }
    Ok(pages_from_ranges(&parse_ranges(spec, page_count)?))
}

/// Assigns unique per-batch stem suffixes so same-named inputs never collide
/// on staging output paths (grouped case-insensitively for Windows FS safety).
fn assign_stem_suffixes(paths: &[PathBuf]) -> Vec<String> {
    let mut used: BTreeMap<String, u32> = BTreeMap::new();
    paths
        .iter()
        .map(|path| {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("document")
                .to_lowercase();
            let taken = used.entry(stem).or_insert(0);
            let suffix = if *taken == 0 {
                String::new()
            } else {
                format!("_{taken}")
            };
            *taken += 1;
            suffix
        })
        .collect()
}

// ---------- batch runner (mirrors imaging.rs) ----------

/// Poison-tolerant lock: a panicked hook must never wedge the batch machine.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct PdfBatchShared {
    jobs: Vec<PdfJob>,
    queue: Mutex<VecDeque<usize>>,
    slots: Mutex<Vec<Option<PdfOutcome>>>,
}

impl PdfBatchShared {
    /// Publishes one file's terminal outcome and fires the finished hook.
    /// The slot is recorded before the hook so a hook panic can never lose it.
    fn record(
        &self,
        index: usize,
        mut slots: MutexGuard<'_, Vec<Option<PdfOutcome>>>,
        outcome: &PdfOutcome,
        hooks: &PdfHooks,
    ) {
        slots[index] = Some(outcome.clone());
        drop(slots);
        (hooks.on_finished)(index, &self.jobs[index].path, outcome);
    }
}

/// Validates + processes every input. Per-file failures never abort the
/// batch; once cancellation is requested, pending files and files interrupted
/// mid-stream become `Canceled` — completed/failed files keep their state.
pub fn pdf_batch(
    paths: &[PathBuf],
    output_dir: &Path,
    op: &PdfOp,
    concurrency_limit: usize,
    cancel: Arc<AtomicBool>,
    hooks: Arc<PdfHooks>,
) -> Vec<PdfOutcome> {
    if paths.is_empty() {
        return Vec::new();
    }

    let total = paths.len();
    let worker_count = total.min(concurrency_limit.max(1));
    let suffixes = assign_stem_suffixes(paths);
    let jobs: Vec<PdfJob> = paths
        .iter()
        .zip(suffixes)
        .map(|(path, suffix)| PdfJob {
            path: path.clone(),
            suffix,
        })
        .collect();

    let shared = Arc::new(PdfBatchShared {
        jobs,
        queue: Mutex::new((0..total).collect::<VecDeque<usize>>()),
        slots: Mutex::new(vec![None; total]),
    });

    let workers: Vec<std::thread::JoinHandle<()>> = (0..worker_count)
        .map(|_| {
            let shared = Arc::clone(&shared);
            let hooks = Arc::clone(&hooks);
            let cancel = Arc::clone(&cancel);
            let op = op.clone();
            let output_dir = output_dir.to_path_buf();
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
                        let outcome = PdfOutcome::Canceled { path: job.path };
                        let slots = lock(&shared.slots);
                        shared.record(index, slots, &outcome, &hooks);
                        continue;
                    }
                    (hooks.on_started)(index, &job.path);
                    let outcome = run_one(&job, &op, &output_dir, &cancel);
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
            slot.clone().unwrap_or_else(|| PdfOutcome::Failed {
                path: job.path.clone(),
                error: AppError::new(
                    AppErrorCode::Io,
                    "internal error: the batch produced no outcome for this file",
                ),
            })
        })
        .collect()
}

// ---------- merge ----------

/// One input file merge had to skip (unreadable, encrypted, …).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedFile {
    pub path: PathBuf,
    pub error: AppError,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MergeOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        output_path: PathBuf,
        staged_file_id: String,
        page_count: u32,
        /// Files intentionally left out because `skip_invalid` was requested.
        skipped: Vec<SkippedFile>,
    },
    #[serde(rename_all = "camelCase")]
    Failed {
        error: AppError,
        failures: Vec<SkippedFile>,
    },
}

/// Remaps every `Reference` inside `value` up by `offset` so two documents
/// can share one object-numbering space (object ids restart from 1 per file).
fn remap_object(value: Object, offset: u32) -> Object {
    match value {
        Object::Reference(id) => Object::Reference((id.0 + offset, id.1)),
        Object::Array(array) => Object::Array(
            array
                .into_iter()
                .map(|item| remap_object(item, offset))
                .collect(),
        ),
        Object::Dictionary(dict) => {
            let mut remapped = Dictionary::new();
            for (key, item) in dict {
                remapped.set(key, remap_object(item, offset));
            }
            Object::Dictionary(remapped)
        }
        Object::Stream(stream) => Object::Stream(lopdf::Stream {
            dict: {
                let mut remapped = Dictionary::new();
                for (key, item) in stream.dict {
                    remapped.set(key, remap_object(item, offset));
                }
                remapped
            },
            content: stream.content,
            allows_compression: stream.allows_compression,
            start_position: stream.start_position,
        }),
        other => other,
    }
}

/// Appends `src`'s whole page tree under `base`'s page-tree root, keeping the
/// source's own page-tree node as an intermediate — inherited attributes
/// inside the source subtree stay intact, and cross-document object ids are
/// made unique by offsetting. Page order: append goes after existing pages.
fn append_document(base: &mut Document, src: &Document) -> Result<(), AppError> {
    let offset = base.max_id;

    for (id, object) in &src.objects {
        let remapped = remap_object(object.clone(), offset);
        base.objects.insert((id.0 + offset, id.1), remapped);
    }
    base.max_id = offset + src.max_id;

    // Source page-tree root remapped into base numbering.
    let src_pages_id = src
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|_| {
            AppError::new(
                AppErrorCode::InvalidInput,
                "malformed document: no page tree",
            )
        })?;
    let src_pages_remapped = (src_pages_id.0 + offset, src_pages_id.1);

    let base_pages_id = base
        .catalog()
        .and_then(|catalog| catalog.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|_| {
            AppError::new(
                AppErrorCode::InvalidInput,
                "malformed document: no page tree",
            )
        })?;

    // Re-parent the source root and append it under the base root.
    let src_count = {
        let src_root = base
            .get_object_mut(src_pages_remapped)
            .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed page tree"))?;
        let dict = src_root
            .as_dict_mut()
            .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed page tree"))?;
        let count = match dict.get(b"Count") {
            Ok(Object::Integer(count)) => *count,
            _ => src.get_pages().len() as i64,
        };
        dict.set("Parent", Object::Reference(base_pages_id));
        count
    };

    // Pre-compute the fallback page count (root /Count may be missing).
    let root_fallback_count = base.get_pages().len() as i64;
    let pages_object = base
        .get_object_mut(base_pages_id)
        .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed page tree"))?;
    let dict = pages_object
        .as_dict_mut()
        .map_err(|_| AppError::new(AppErrorCode::InvalidInput, "malformed page tree"))?;
    let existing = match dict.get(b"Kids") {
        Ok(Object::Array(array)) => array.clone(),
        _ => Vec::new(),
    };
    let mut kids = existing;
    kids.push(Object::Reference(src_pages_remapped));
    dict.set("Kids", kids);
    let base_count = match dict.get(b"Count") {
        Ok(Object::Integer(count)) => *count,
        _ => root_fallback_count,
    };
    dict.set("Count", base_count + src_count);

    base.prune_objects();
    Ok(())
}

/// Merges files in order. When `skip_invalid` is false, every file must load
/// or the merge fails listing each failure honestly; when true, unreadable
/// files are skipped and reported in `skipped` — never silently.
pub fn merge_pdfs(
    files: &[PathBuf],
    output_path: &Path,
    skip_invalid: bool,
    cancel: &AtomicBool,
) -> MergeOutcome {
    use AppErrorCode::*;

    if files.is_empty() {
        return MergeOutcome::Failed {
            error: AppError::new(InvalidInput, "no PDF files were provided"),
            failures: Vec::new(),
        };
    }
    if cancel.load(Ordering::Relaxed) {
        return MergeOutcome::Failed {
            error: AppError::new(Canceled, "canceled"),
            failures: Vec::new(),
        };
    }

    let mut loaded: Vec<(PathBuf, Document)> = Vec::with_capacity(files.len());
    let mut failures: Vec<SkippedFile> = Vec::new();
    for path in files {
        if let Err(error) = validate_read_path(path) {
            failures.push(SkippedFile {
                path: path.clone(),
                error,
            });
            continue;
        }
        match load_document(path) {
            Ok(doc) => loaded.push((path.clone(), doc)),
            Err(error) => failures.push(SkippedFile {
                path: path.clone(),
                error,
            }),
        }
    }

    if !failures.is_empty() && !skip_invalid {
        let first = &failures[0];
        return MergeOutcome::Failed {
            error: AppError::new(
                InvalidInput,
                format!(
                    "cannot merge — {} could not be read: {}{}",
                    first.path.display(),
                    first.error.message,
                    if failures.len() > 1 {
                        format!(" (and {} more)", failures.len() - 1)
                    } else {
                        String::new()
                    }
                ),
            ),
            failures,
        };
    }
    if loaded.is_empty() {
        return MergeOutcome::Failed {
            error: AppError::new(InvalidInput, "none of the files could be read"),
            failures,
        };
    }

    let mut base = loaded.remove(0).1;
    for (_, document) in &loaded {
        if let Err(error) = append_document(&mut base, document) {
            return MergeOutcome::Failed { error, failures };
        }
    }

    let page_count = base.get_pages().len() as u32;
    if let Err(error) = write_document(&mut base, output_path) {
        return MergeOutcome::Failed { error, failures };
    }

    MergeOutcome::Completed {
        output_path: output_path.to_path_buf(),
        staged_file_id: next_staged_id(),
        page_count,
        skipped: failures,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    // ---------- fixture generation (via lopdf itself) ----------

    fn add_object(doc: &mut Document, object: Object) -> ObjectId {
        doc.max_id += 1;
        let id: ObjectId = (doc.max_id, 0);
        doc.objects.insert(id, object);
        id
    }

    /// Builds a minimal valid PDF with one page per text marker, written to
    /// `path`. Each page carries `BT /F1 12 Tf 72 720 Td (marker) Tj ET`.
    fn fixture_pdf(path: &Path, page_markers: &[&str]) {
        let mut doc = Document::new();

        let font_id = {
            let mut font = Dictionary::new();
            font.set("Type", Object::from("Font".to_string()));
            font.set("Subtype", Object::from("Type1".to_string()));
            font.set("BaseFont", Object::from("Helvetica".to_string()));
            font.set("Encoding", Object::from("WinAnsiEncoding".to_string()));
            add_object(&mut doc, Object::Dictionary(font))
        };

        let mut page_ids: Vec<ObjectId> = Vec::with_capacity(page_markers.len());
        for (index, marker) in page_markers.iter().enumerate() {
            // An empty marker models a scanned page: graphics ops only, no
            // text operators → nothing extractable.
            let content = if marker.trim().is_empty() {
                "q 1 0 0 RG 100 100 200 200 re S Q".to_string()
            } else {
                format!("BT /F1 12 Tf 72 720 Td ({marker} page {}) Tj ET", index + 1)
            };
            let stream = lopdf::Stream::new(Dictionary::new(), content.into_bytes());
            let content_id = add_object(&mut doc, Object::Stream(stream));

            let mut resources = Dictionary::new();
            let mut fonts = Dictionary::new();
            fonts.set("F1", Object::Reference(font_id));
            resources.set("Font", Object::Dictionary(fonts));

            let mut page = Dictionary::new();
            page.set("Type", Object::from("Page".to_string()));
            page.set(
                "MediaBox",
                Object::Array(vec![0.into(), 0.into(), 612.into(), 792.into()]),
            );
            page.set("Resources", Object::Dictionary(resources));
            page.set(
                "Contents",
                Object::Array(vec![Object::Reference(content_id)]),
            );
            let page_id = add_object(&mut doc, Object::Dictionary(page));
            page_ids.push(page_id);
        }

        let mut pages = Dictionary::new();
        pages.set("Type", Object::from("Pages".to_string()));
        pages.set(
            "Kids",
            page_ids
                .iter()
                .map(|id| Object::Reference(*id))
                .collect::<Vec<_>>(),
        );
        pages.set("Count", page_ids.len() as i64);
        let pages_id = add_object(&mut doc, Object::Dictionary(pages));

        for page_id in &page_ids {
            let page = doc.get_object_mut(*page_id).expect("page object");
            let dict = page.as_dict_mut().expect("page dict");
            dict.set("Parent", Object::Reference(pages_id));
        }

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::from("Catalog".to_string()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = add_object(&mut doc, Object::Dictionary(catalog));
        doc.trailer.set("Root", Object::Reference(catalog_id));

        doc.save(path).expect("save fixture pdf");
    }

    fn page_count_of(path: &Path) -> u32 {
        load_document(path).expect("load").get_pages().len() as u32
    }

    fn text_of(path: &Path, page: u32) -> String {
        load_document(path)
            .and_then(|doc| {
                doc.extract_text(&[page])
                    .map_err(|e| AppError::new(AppErrorCode::Io, format!("{e}")))
            })
            .expect("extract text")
    }

    fn run_paths(paths: &[PathBuf], op: &PdfOp, output_dir: &Path) -> Vec<PdfOutcome> {
        pdf_batch(
            paths,
            output_dir,
            op,
            MAX_CONCURRENCY,
            Arc::new(AtomicBool::new(false)),
            Arc::new(PdfHooks::quiet()),
        )
    }

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn expect_single_output(outcome: &PdfOutcome) -> (PathBuf, u32) {
        match outcome {
            PdfOutcome::Completed { outputs, .. } => {
                assert_eq!(outputs.len(), 1, "expected one output, got {outputs:?}");
                let entry = &outputs[0];
                (entry.output_path.clone(), entry.page_count)
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    fn expect_failed(outcome: &PdfOutcome) -> &AppError {
        match outcome {
            PdfOutcome::Failed { error, .. } => error,
            other => panic!("expected failed, got {other:?}"),
        }
    }

    // ---------- parsing ----------

    #[test]
    fn parse_ranges_basic_and_open_ends() {
        assert_eq!(
            parse_ranges("1-3,5,8-", 10).expect("parse"),
            vec![(1, 3), (5, 5), (8, 10)]
        );
        assert_eq!(parse_ranges("2", 4).expect("parse"), vec![(2, 2)]);
        assert_eq!(
            parse_ranges(" 1 - 3 , 4 ", 4).expect("parse"),
            vec![(1, 3), (4, 4)]
        );
        // Duplicates are preserved as written (they are the user's explicit
        // intent; split-range may produce overlapping files on purpose).
        assert_eq!(parse_ranges("2,2", 4).expect("parse"), vec![(2, 2), (2, 2)]);
    }

    #[test]
    fn parse_ranges_rejects_invalid_specs() {
        let error = parse_ranges("", 5).expect_err("empty spec");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_ranges("0", 5).expect_err("page zero");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_ranges("6-", 5).expect_err("start beyond count");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("5 pages"), "got {error:?}");

        let error = parse_ranges("2-9", 5).expect_err("end beyond count");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_ranges("3-2", 5).expect_err("reversed range");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_ranges("a-2", 5).expect_err("non numeric");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_ranges("1-3-5", 5).expect_err("double dash");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn parse_order_and_rejects() {
        assert_eq!(parse_order("3,1,2", 3).expect("parse"), vec![3, 1, 2]);
        assert_eq!(parse_order("reverse", 3).expect("parse"), vec![3, 2, 1]);
        assert_eq!(parse_order("REVERSE", 2).expect("parse"), vec![2, 1]);

        let error = parse_order("1,2", 3).expect_err("incomplete permutation");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("got 2 of 3"), "got {error:?}");

        let error = parse_order("1,1,2", 3).expect_err("duplicate");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_order("1,2,4", 3).expect_err("beyond count");
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let error = parse_order("", 3).expect_err("empty");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn summarize_pages_compacts_runs() {
        assert_eq!(
            summarize_pages(&pages_from_ranges(&[(1, 3), (5, 5)])),
            "pages 1-3,5"
        );
        assert_eq!(summarize_pages(&pages_from_ranges(&[(2, 2)])), "pages 2");
        assert_eq!(
            summarize_pages(&pages_from_ranges(&[(1, 10)])),
            "pages 1-10"
        );
    }

    // ---------- extract / split ----------

    #[test]
    fn extract_pages_produces_subset_and_keeps_text() {
        let dir = temp_dir();
        let source = dir.path().join("notes.pdf");
        fixture_pdf(&source, &["alpha", "beta", "gamma", "delta"]);
        assert_eq!(page_count_of(&source), 4);

        let outcome = run_paths(
            std::slice::from_ref(&source),
            &PdfOp::Extract {
                pages: "1,3".to_string(),
            },
            dir.path(),
        );
        let (output_path, page_count) = expect_single_output(outcome.first().expect("outcome"));
        assert_eq!(page_count, 2);
        assert!(text_of(&output_path, 1).contains("alpha"));
        assert!(text_of(&output_path, 2).contains("gamma"));
        assert_eq!(page_count_of(&output_path), 2);
        // The source was never modified.
        assert_eq!(page_count_of(&source), 4);
    }

    #[test]
    fn extract_open_range_closes_at_last_page() {
        let dir = temp_dir();
        let source = dir.path().join("doc.pdf");
        fixture_pdf(&source, &["p1", "p2", "p3", "p4", "p5"]);

        let outcome = run_paths(
            &[source],
            &PdfOp::Extract {
                pages: "3-".to_string(),
            },
            dir.path(),
        );
        let (output_path, page_count) = expect_single_output(outcome.first().expect("outcome"));
        assert_eq!(page_count, 3, "open range must close at the final page");
        assert!(text_of(&output_path, 1).contains("p3 page"));
        assert!(text_of(&output_path, 3).contains("p5 page"));
    }

    #[test]
    fn split_range_mode_one_output_per_range() {
        let dir = temp_dir();
        let source = dir.path().join("report.pdf");
        fixture_pdf(&source, &["one", "two", "three", "four", "five"]);

        let outcome = run_paths(
            &[source],
            &PdfOp::Split {
                ranges: "1-3,5,4".to_string(),
                mode: SplitMode::Range,
            },
            dir.path(),
        );
        let outcome = outcome.first().expect("outcome");
        match outcome {
            PdfOutcome::Completed { outputs, .. } => {
                assert_eq!(outputs.len(), 3);
                assert_eq!(outputs[0].label, "pages 1-3");
                assert_eq!(outputs[1].label, "page 5");
                assert_eq!(outputs[2].label, "page 4");
                assert_eq!(outputs[0].page_count, 3);
                assert_eq!(outputs[1].page_count, 1);
                assert_eq!(outputs[2].page_count, 1);
                let names: Vec<String> = outputs
                    .iter()
                    .map(|o| {
                        o.output_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("")
                            .to_string()
                    })
                    .collect();
                assert!(names[0].ends_with("_pages-1-3.pdf"), "names {names:?}");
                assert!(names[1].ends_with("_page-5.pdf"), "names {names:?}");
                assert!(names[2].ends_with("_page-4.pdf"), "names {names:?}");
                assert!(text_of(&outputs[1].output_path, 1).contains("five"));
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn split_page_mode_one_output_per_page() {
        let dir = temp_dir();
        let source = dir.path().join("scan.pdf");
        fixture_pdf(&source, &["first", "second", "third"]);

        let outcome = run_paths(
            &[source],
            &PdfOp::Split {
                ranges: "1-3".to_string(),
                mode: SplitMode::Page,
            },
            dir.path(),
        );
        let outcome = outcome.first().expect("outcome");
        match outcome {
            PdfOutcome::Completed { outputs, .. } => {
                assert_eq!(outputs.len(), 3);
                for (index, output) in outputs.iter().enumerate() {
                    assert_eq!(output.page_count, 1);
                    assert_eq!(output.label, format!("page {}", index + 1));
                    assert!(
                        text_of(&output.output_path, 1)
                            .contains(["first page", "second page", "third page"][index],)
                    );
                }
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn open_ended_split_range_per_file_page_counts() {
        // Two documents with different page counts; the open range must
        // close per document, and both must complete.
        let dir = temp_dir();
        let short = dir.path().join("short.pdf");
        let long = dir.path().join("long.pdf");
        fixture_pdf(&short, &["s1", "s2"]);
        fixture_pdf(&long, &["l1", "l2", "l3", "l4", "l5", "l6"]);

        let outcomes = run_paths(
            &[short, long],
            &PdfOp::Split {
                ranges: "2-".to_string(),
                mode: SplitMode::Range,
            },
            dir.path(),
        );
        assert_eq!(outcomes.len(), 2);
        assert!(
            matches!(outcomes[0], PdfOutcome::Completed { .. }),
            "{outcomes:?}"
        );
        assert!(
            matches!(outcomes[1], PdfOutcome::Completed { .. }),
            "{outcomes:?}"
        );
        let counts: Vec<u32> = outcomes
            .iter()
            .flat_map(|outcome| match outcome {
                PdfOutcome::Completed { outputs, .. } => {
                    outputs.iter().map(|o| o.page_count).collect()
                }
                _ => Vec::new(),
            })
            .collect();
        assert_eq!(
            counts,
            vec![1, 5],
            "each document's open range closes at its own last page"
        );
    }

    // ---------- rotate ----------

    #[test]
    fn rotate_sets_absolute_page_rotation() {
        let dir = temp_dir();
        let source = dir.path().join("r.pdf");
        fixture_pdf(&source, &["a", "b"]);

        // 90° then 180° again on the same source: absolute sets, not additive.
        let (first, _) = expect_single_output(
            run_paths(
                std::slice::from_ref(&source),
                &PdfOp::Rotate {
                    degrees: 90,
                    pages: String::new(),
                },
                dir.path(),
            )
            .first()
            .expect("outcome"),
        );
        let doc = load_document(&first).expect("load rotated");
        for (_, page_id) in doc.get_pages() {
            let dict = doc.get_dictionary(page_id).expect("page dict");
            assert_eq!(dict.get(b"Rotate").and_then(Object::as_i64).ok(), Some(90));
        }

        // Rotate the rotated output by 270: (90 + 270) % 360 = 0 → identity
        // mod 360, which is also the 360° round-trip rule.
        let (second, _) = expect_single_output(
            run_paths(
                std::slice::from_ref(&first),
                &PdfOp::Rotate {
                    degrees: 270,
                    pages: String::new(),
                },
                dir.path(),
            )
            .first()
            .expect("outcome"),
        );
        let doc = load_document(&second).expect("load twice rotated");
        for (_, page_id) in doc.get_pages() {
            let dict = doc.get_dictionary(page_id).expect("page dict");
            assert_eq!(
                dict.get(b"Rotate").and_then(Object::as_i64).ok(),
                Some(0),
                "(90 + 270) % 360 must normalize to 0"
            );
        }
    }

    #[test]
    fn rotate_selection_rotates_only_selected_pages() {
        let dir = temp_dir();
        let source = dir.path().join("rsel.pdf");
        fixture_pdf(&source, &["a", "b", "c"]);

        let (output, page_count) = expect_single_output(
            run_paths(
                &[source],
                &PdfOp::Rotate {
                    degrees: 180,
                    pages: "2,3".to_string(),
                },
                dir.path(),
            )
            .first()
            .expect("outcome"),
        );
        assert_eq!(page_count, 3);
        let doc = load_document(&output).expect("load");
        let pages = doc.get_pages();
        for (page_number, page_id) in &pages {
            let dict = doc.get_dictionary(*page_id).expect("page dict");
            let rotation = dict.get(b"Rotate").and_then(Object::as_i64).ok();
            if *page_number <= 1 {
                assert!(
                    rotation.is_none(),
                    "page 2 must be untouched, got {rotation:?}"
                );
            } else {
                assert_eq!(rotation, Some(180));
            }
        }
    }

    #[test]
    fn rotate_rejects_page_beyond_count() {
        let dir = temp_dir();
        let source = dir.path().join("rover.pdf");
        fixture_pdf(&source, &["a"]);

        let outcomes = run_paths(
            &[source],
            &PdfOp::Rotate {
                degrees: 90,
                pages: "5".to_string(),
            },
            dir.path(),
        );
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("1 pages"), "got {error:?}");
    }

    // ---------- reorder ----------

    #[test]
    fn reorder_moves_pages_and_text_follows() {
        let dir = temp_dir();
        let source = dir.path().join("ord.pdf");
        fixture_pdf(&source, &["A", "B", "C", "D"]);

        let (output, _) = expect_single_output(
            run_paths(
                std::slice::from_ref(&source),
                &PdfOp::Reorder {
                    order: "3,1,2,4".to_string(),
                },
                dir.path(),
            )
            .first()
            .expect("outcome"),
        );
        assert_eq!(page_count_of(&output), 4);
        assert!(text_of(&output, 1).contains("C"));
        assert!(text_of(&output, 2).contains("A"));
        assert!(text_of(&output, 3).contains("B"));
        assert!(text_of(&output, 4).contains("D"));
        assert_eq!(page_count_of(&source), 4, "source untouched");
    }

    #[test]
    fn reorder_reverse_keyword_and_permutation_validation() {
        let dir = temp_dir();
        let source = dir.path().join("rev.pdf");
        fixture_pdf(&source, &["1", "2", "3"]);

        let (output, _) = expect_single_output(
            run_paths(
                std::slice::from_ref(&source),
                &PdfOp::Reorder {
                    order: "reverse".to_string(),
                },
                dir.path(),
            )
            .first()
            .expect("outcome"),
        );
        assert!(text_of(&output, 1).contains("3 page"));
        assert!(text_of(&output, 3).contains("1 page"));

        let outcomes = run_paths(
            &[source],
            &PdfOp::Reorder {
                order: "1,2".to_string(),
            },
            dir.path(),
        );
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("got 2 of 3"), "got {error:?}");
    }

    // ---------- merge ----------

    #[test]
    fn merge_preserves_order_and_updates_counts() {
        let dir = temp_dir();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        fixture_pdf(&a, &["alpha1", "alpha2"]);
        fixture_pdf(&b, &["beta1", "beta2", "beta3"]);

        let output = dir.path().join("merged.pdf");
        let outcome = merge_pdfs(
            &[a.clone(), b.clone()],
            &output,
            false,
            &AtomicBool::new(false),
        );
        match outcome {
            MergeOutcome::Completed {
                output_path,
                page_count,
                skipped,
                ..
            } => {
                assert_eq!(skipped.len(), 0);
                assert_eq!(page_count, 5);
                assert_eq!(page_count_of(&output_path), 5);
                let doc = load_document(&output_path).expect("load merged");
                let text = doc
                    .extract_text(&[1, 2, 3, 4, 5])
                    .expect("extract merged text");
                assert!(text.contains("alpha1"));
                assert!(text.contains("alpha2"));
                assert!(text.contains("beta1"));
                assert!(text.contains("beta2"));
                assert!(text.contains("beta3"));
                // Order: document A's markers come before document B's.
                let alpha_last = text.rfind("alpha2").expect("alpha2 present");
                let beta_first = text.find("beta1").expect("beta1 present");
                assert!(alpha_last < beta_first, "order preserved ({text:?})");
            }
            other => panic!("expected merge completion, got {other:?}"),
        }
    }

    #[test]
    fn merge_three_documents() {
        let dir = temp_dir();
        let files: Vec<PathBuf> = ["m1.pdf", "m2.pdf", "m3.pdf"]
            .iter()
            .map(|name| {
                let path = dir.path().join(name);
                fixture_pdf(&path, &["x"]);
                path
            })
            .collect();
        let output = dir.path().join("m-merged.pdf");
        match merge_pdfs(&files, &output, false, &AtomicBool::new(false)) {
            MergeOutcome::Completed { page_count, .. } => assert_eq!(page_count, 3),
            other => panic!("merge must complete, got {other:?}"),
        }
    }

    #[test]
    fn merge_invalid_file_fails_up_front_without_output() {
        let dir = temp_dir();
        let good = dir.path().join("good.pdf");
        let bad = dir.path().join("bad.pdf");
        fixture_pdf(&good, &["g1"]);
        std::fs::write(&bad, b"not a pdf").expect("write garbage");

        let output = dir.path().join("should-not-exist.pdf");
        match merge_pdfs(
            &[good.clone(), bad.clone()],
            &output,
            false,
            &AtomicBool::new(false),
        ) {
            MergeOutcome::Failed { failures, error } => {
                assert_eq!(failures.len(), 1);
                assert_eq!(failures[0].path, bad);
                assert_eq!(failures[0].error.code, AppErrorCode::InvalidInput);
                assert!(error.message.contains("bad.pdf"), "got {error:?}");
                assert!(!output.exists(), "failed merge must not produce output");
            }
            other => panic!("expected failure, got {other:?}"),
        }
        assert_eq!(page_count_of(&good), 1, "inputs untouched");
    }

    #[test]
    fn merge_skip_invalid_proceeds_and_reports() {
        let dir = temp_dir();
        let good = dir.path().join("good.pdf");
        let bad = dir.path().join("bad.pdf");
        fixture_pdf(&good, &["g1", "g2"]);
        std::fs::write(&bad, b"not a pdf").expect("write garbage");

        let output = dir.path().join("merged.pdf");
        match merge_pdfs(
            &[good.clone(), bad.clone()],
            &output,
            true,
            &AtomicBool::new(false),
        ) {
            MergeOutcome::Completed {
                page_count,
                skipped,
                ..
            } => {
                assert_eq!(page_count, 2);
                assert_eq!(skipped.len(), 1);
                assert_eq!(skipped[0].path, bad);
            }
            other => panic!("expected completion with skips, got {other:?}"),
        }
    }

    #[test]
    fn merge_empty_selection_fails() {
        let dir = temp_dir();
        let output = dir.path().join("out.pdf");
        match merge_pdfs(&[], &output, false, &AtomicBool::new(false)) {
            MergeOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::InvalidInput);
                assert!(error.message.contains("no PDF files"), "got {error:?}");
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn merge_cancel_reports_canceled() {
        let dir = temp_dir();
        let a = dir.path().join("a.pdf");
        fixture_pdf(&a, &["a"]);
        let output = dir.path().join("c.pdf");
        match merge_pdfs(&[a], &output, false, &AtomicBool::new(true)) {
            MergeOutcome::Failed { error, failures } => {
                assert_eq!(error.code, AppErrorCode::Canceled);
                assert!(failures.is_empty());
            }
            other => panic!("expected cancel failure, got {other:?}"),
        }
    }

    // ---------- batch semantics ----------

    #[test]
    fn batch_per_file_failure_does_not_abort_the_batch() {
        let dir = temp_dir();
        let good = dir.path().join("good.pdf");
        let bad = dir.path().join("bad.pdf");
        let good2 = dir.path().join("good2.pdf");
        fixture_pdf(&good, &["g1", "g2"]);
        std::fs::write(&bad, b"garbage").expect("garbage");
        fixture_pdf(&good2, &["h1", "h2"]);

        let outcomes = run_paths(
            &[good, bad, good2],
            &PdfOp::Rotate {
                degrees: 90,
                pages: String::new(),
            },
            dir.path(),
        );
        assert_eq!(outcomes.len(), 3);
        assert!(matches!(outcomes[0], PdfOutcome::Completed { .. }));
        assert!(matches!(outcomes[1], PdfOutcome::Failed { .. }));
        assert!(matches!(outcomes[2], PdfOutcome::Completed { .. }));
    }

    #[test]
    fn batch_same_named_inputs_never_collide() {
        let dir = temp_dir();
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("sub dir");
        let a = dir.path().join("photo.pdf");
        let b = sub.join("photo.pdf");
        fixture_pdf(&a, &["a1", "a2"]);
        fixture_pdf(&b, &["b1", "b2"]);

        let outcomes = run_paths(
            &[a, b],
            &PdfOp::Rotate {
                degrees: 180,
                pages: String::new(),
            },
            dir.path(),
        );
        assert_eq!(outcomes.len(), 2);
        let mut names: Vec<String> = Vec::new();
        for outcome in &outcomes {
            match outcome {
                PdfOutcome::Completed { outputs, .. } => {
                    assert_eq!(outputs.len(), 1);
                    names.push(
                        outputs[0]
                            .output_path
                            .file_name()
                            .unwrap()
                            .to_string_lossy()
                            .to_string(),
                    );
                }
                other => panic!("expected completed, got {other:?}"),
            }
        }
        names.sort();
        assert_ne!(names[0], names[1], "same-stem outputs never collide");
        for name in &names {
            assert!(name.starts_with("photo"), "names {names:?}");
        }
    }

    #[test]
    fn batch_cancel_before_start_marks_all_canceled() {
        let dir = temp_dir();
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        fixture_pdf(&a, &["a"]);
        fixture_pdf(&b, &["b"]);

        let outcomes = pdf_batch(
            &[a, b],
            dir.path(),
            &PdfOp::Rotate {
                degrees: 90,
                pages: String::new(),
            },
            2,
            Arc::new(AtomicBool::new(true)),
            Arc::new(PdfHooks::quiet()),
        );
        assert_eq!(outcomes.len(), 2);
        assert!(
            outcomes
                .iter()
                .all(|o| matches!(o, PdfOutcome::Canceled { .. }))
        );
    }

    // ---------- wire shapes ----------

    #[test]
    fn pdf_op_deserializes_wire_shape() {
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "split", "ranges": "1-3,5", "mode": "range"
            }))
            .expect("deserialize"),
            PdfOp::Split {
                ranges: "1-3,5".to_string(),
                mode: SplitMode::Range
            }
        );
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "split", "ranges": "2", "mode": "page"
            }))
            .expect("deserialize"),
            PdfOp::Split {
                ranges: "2".to_string(),
                mode: SplitMode::Page
            }
        );
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "rotate", "degrees": 180, "pages": ""
            }))
            .expect("deserialize"),
            PdfOp::Rotate {
                degrees: 180,
                pages: String::new()
            }
        );
    }

    #[test]
    fn pdf_outcome_serializes_camel_case_outputs() {
        let completed = PdfOutcome::Completed {
            path: PathBuf::from("/tmp/in.pdf"),
            outputs: vec![OutputEntry {
                staged_file_id: "staged-0".to_string(),
                output_path: PathBuf::from("/tmp/out.pdf"),
                label: "pages 1-3".to_string(),
                page_count: 3,
            }],
        };
        let value = serde_json::to_value(&completed).expect("serialize");
        assert_eq!(value["kind"], Value::String("completed".into()));
        let outputs = value["outputs"].as_array().expect("outputs array");
        assert_eq!(outputs[0]["stagedFileId"], Value::String("staged-0".into()));
        assert_eq!(outputs[0]["label"], Value::String("pages 1-3".into()));
        assert_eq!(outputs[0]["pageCount"], Value::from(3));

        let failed = PdfOutcome::Failed {
            path: PathBuf::from("/tmp/in.pdf"),
            error: AppError::new(AppErrorCode::InvalidInput, "bad"),
        };
        let value = serde_json::to_value(&failed).expect("serialize");
        assert_eq!(value["kind"], Value::String("failed".into()));
        assert_eq!(
            value["error"]["code"],
            Value::String("invalid_input".into())
        );
    }

    #[test]
    fn merge_outcome_serializes_camel_case() {
        let completed = MergeOutcome::Completed {
            output_path: PathBuf::from("/tmp/merged.pdf"),
            staged_file_id: "staged-1".to_string(),
            page_count: 5,
            skipped: vec![SkippedFile {
                path: PathBuf::from("/tmp/bad.pdf"),
                error: AppError::new(AppErrorCode::InvalidInput, "corrupt"),
            }],
        };
        let value = serde_json::to_value(&completed).expect("serialize");
        assert_eq!(value["kind"], Value::String("completed".into()));
        assert_eq!(value["pageCount"], Value::from(5));
        assert_eq!(value["stagedFileId"], Value::String("staged-1".into()));
        let skipped = value["skipped"].as_array().expect("skipped array");
        assert_eq!(skipped[0]["path"], Value::String("/tmp/bad.pdf".into()));
        assert_eq!(
            skipped[0]["error"]["code"],
            Value::String("invalid_input".into())
        );
    }

    // ---------- encrypted & corrupt input honesty ----------

    #[test]
    fn garbage_input_is_honest_invalid_input() {
        let dir = temp_dir();
        let bad = dir.path().join("bad.pdf");
        std::fs::write(&bad, b"this is not a pdf").expect("write garbage");

        for op in [
            PdfOp::Extract {
                pages: "1".to_string(),
            },
            PdfOp::Rotate {
                degrees: 90,
                pages: String::new(),
            },
            PdfOp::Reorder {
                order: "1,1".to_string(),
            },
        ] {
            let outcomes = run_paths(std::slice::from_ref(&bad), &op, dir.path());
            let error = expect_failed(outcomes.first().expect("outcome"));
            assert_eq!(
                error.code,
                AppErrorCode::InvalidInput,
                "op {op:?}: {error:?}"
            );
            assert!(!error.message.is_empty());
        }
    }

    #[test]
    fn text_document_rejected_for_pdf_extension() {
        let dir = temp_dir();
        let fake = dir.path().join("fake.pdf");
        std::fs::write(&fake, b"%PDF-1.4\ntruncated nonsense").expect("write");

        let outcome = run_paths(
            &[fake],
            &PdfOp::Extract {
                pages: "1".to_string(),
            },
            dir.path(),
        );
        expect_failed(outcome.first().expect("outcome"));
    }

    // ================================================================
    // M7 tests: wire shapes, validation, and every new operation
    // ================================================================

    // ---------- M7 wire shapes (serialized forms must match the frontend) ----------

    #[test]
    fn pdf_op_m7_wire_shapes() {
        // Internally tagged newtype variants flatten their struct fields.
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "metadata",
                "title": "New Title",
                "creationDate": "D:20261109000000"
            }))
            .expect("deserialize metadata"),
            PdfOp::Metadata(MetaEdit {
                title: Some("New Title".to_string()),
                creation_date: Some("D:20261109000000".to_string()),
                ..Default::default()
            })
        );
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "convert", "format": "text"
            }))
            .expect("deserialize convert"),
            PdfOp::Convert {
                format: ConvertFormat::Text
            }
        );
        let protect = serde_json::from_value::<PdfOp>(json!({
            "op": "protect",
            "options": {
                "password": "pw",
                "ownerPassword": "owner",
                "allowPrint": true,
                "allowCopy": false,
                "allowModify": false
            }
        }))
        .expect("deserialize protect");
        match protect {
            PdfOp::Protect { options } => {
                assert_eq!(options.password, "pw");
                assert_eq!(options.owner_password, "owner");
                assert!(options.allow_print);
                assert!(!options.allow_copy);
                assert!(!options.allow_modify);
            }
            other => panic!("expected Protect, got {other:?}"),
        }
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({
                "op": "unlock", "password": "pw"
            }))
            .expect("deserialize unlock"),
            PdfOp::Unlock {
                password: "pw".to_string()
            }
        );
        let page_numbers = serde_json::from_value::<PdfOp>(json!({
            "op": "page_numbers",
            "format": "{n} / {total}",
            "start": 3,
            "fontSize": 12,
            "position": "bottom_center",
            "marginPt": 24
        }))
        .expect("deserialize page_numbers");
        match page_numbers {
            PdfOp::PageNumbers(options) => {
                assert_eq!(options.format, "{n} / {total}");
                assert_eq!(options.start, 3);
                assert_eq!(options.font_size, 12);
                assert_eq!(options.position, StampAnchor::BottomCenter);
                assert_eq!(options.margin_pt, 24);
            }
            other => panic!("expected PageNumbers, got {other:?}"),
        }
        let watermark = serde_json::from_value::<PdfOp>(json!({
            "op": "watermark",
            "kind": "text",
            "text": "CONFIDENTIAL",
            "imagePath": "",
            "color": "red",
            "fontSize": 48,
            "scalePercent": 100,
            "opacityPercent": 50,
            "rotationDegrees": 45,
            "position": "center",
            "marginPt": 0
        }))
        .expect("deserialize watermark");
        match watermark {
            PdfOp::Watermark(options) => {
                assert_eq!(options.kind, WatermarkKind::Text);
                assert_eq!(options.text, "CONFIDENTIAL");
                assert_eq!(options.color, StampColor::Red);
                assert_eq!(options.font_size, 48);
                assert_eq!(options.opacity_percent, 50);
                assert_eq!(options.rotation_degrees, 45);
                assert_eq!(options.position, StampAnchor::Center);
            }
            other => panic!("expected Watermark, got {other:?}"),
        }
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({"op": "compress"})).expect("compress"),
            PdfOp::Compress
        );
        assert_eq!(
            serde_json::from_value::<PdfOp>(json!({"op": "repair"})).expect("repair"),
            PdfOp::Repair
        );
    }

    #[test]
    fn pdf_metadata_view_serializes_camel_case() {
        let view = PdfMetadataView {
            page_count: 3,
            encrypted: false,
            version: "1.5".to_string(),
            title: Some("t".to_string()),
            ..Default::default()
        };
        let value = serde_json::to_value(&view).expect("serialize");
        assert_eq!(value["pageCount"], Value::from(3));
        assert_eq!(value["encrypted"], Value::Bool(false));
        assert_eq!(value["creationDate"], Value::Null);
    }

    // ---------- M7 validation helpers ----------

    #[test]
    fn validate_pdf_date_accepts_spec_forms() {
        for value in [
            "D:20260109",              // date only
            "D:2026010912",            // truncated to hours
            "D:20260109123456",        // full date-time
            "D:20260109123456+02'00'", // offset
            "D:20260109123456+01",     // truncated offset
            "D:20260109123456Z",       // UTC
            "20250430235959",          // no D: prefix
            "D:20240229120000",        // leap day in a leap year
        ] {
            assert!(validate_pdf_date(value).is_ok(), "expected valid: {value}");
        }
    }

    #[test]
    fn validate_pdf_date_rejects_bad_fields() {
        for value in [
            "D:20260229",              // Feb 29 in a non-leap year
            "D:20261309",              // month 13
            "D:20260100",              // day 00
            "D:20260132",              // day 32
            "D:2026010924",            // hour 24
            "D:202601091061",          // minute 61
            "D:2026010912345",         // truncated second
            "D:20260109123456+25'00'", // offset hour 25
            "D:notayear",
            "D:",
        ] {
            assert!(
                validate_pdf_date(value).is_err(),
                "expected invalid: {value}"
            );
        }
    }

    #[test]
    fn winansi_covers_latin1_and_rejects_rest() {
        let encoded = encode_winansi("résumé – €").expect("all encodable");
        assert_eq!(encoded[1], 0xE9); // é
        assert_eq!(encoded[encoded.len() - 3], 0x96); // –
        assert_eq!(encoded[encoded.len() - 1], 0x80); // €
        let error = encode_winansi("emoji 😀").expect_err("emoji rejected");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
    }

    #[test]
    fn pdf_text_encoding_switches_to_utf16be() {
        assert_eq!(encode_pdf_text("plain"), b"plain".to_vec());
        let encoded = encode_pdf_text("naï");
        assert_eq!(&encoded[..2], b"\xFE\xFF"); // Unicode BOM
    }

    // ---------- M7: metadata ----------

    #[test]
    fn metadata_edit_updates_and_preserves_fields() {
        let dir = temp_dir();
        let input = dir.path().join("meta.pdf");
        fixture_pdf(&input, &["alpha"]);

        // Add an existing (indirect) Info dict with a custom field.
        let mut doc = Document::load(&input).expect("load fixture");
        let mut info = Dictionary::new();
        info.set("Author", Object::string_literal(b"Original Author"));
        info.set("LibraryRef", Object::string_literal(b"keep-me"));
        let info_id = doc.add_object(info);
        doc.trailer.set("Info", Object::Reference(info_id));
        doc.save(&input).expect("save fixture with info");

        let edit = MetaEdit {
            title: Some("Edited Title".to_string()),
            author: None, // left unchanged
            creation_date: Some("D:20260109093000-01'00'".to_string()),
            ..Default::default()
        };
        let output = dir.path().join("out");
        std::fs::create_dir_all(&output).expect("output dir");
        let (label, page_count) = {
            let loaded = load_document(&input).expect("load");
            op_metadata(&loaded, &edit, &output.join("meta_metadata.pdf")).expect("op_metadata")
        };
        assert!(label.contains("metadata updated (2 fields)"));
        assert_eq!(page_count, 1);

        let meta = Document::load_metadata(output.join("meta_metadata.pdf")).expect("metadata");
        assert_eq!(meta.title.as_deref(), Some("Edited Title"));
        assert_eq!(meta.author.as_deref(), Some("Original Author"));
        assert_eq!(
            meta.creation_date.as_deref(),
            Some("D:20260109093000-01'00'")
        );
        let reloaded = Document::load(output.join("meta_metadata.pdf")).expect("reload");
        let info_dict = {
            let info_ref = reloaded
                .trailer
                .get(b"Info")
                .and_then(Object::as_reference)
                .expect("info reference");
            reloaded
                .get_object(info_ref)
                .and_then(|object| object.as_dict())
                .expect("info dict")
        };
        assert_eq!(
            info_dict
                .get(b"LibraryRef")
                .ok()
                .and_then(|object| object.as_str().ok())
                .map(|bytes| String::from_utf8_lossy(bytes).to_string()),
            Some("keep-me".to_string())
        );
        // The original file is untouched aside from the fixture itself.
        assert_eq!(page_count, 1);
    }

    #[test]
    fn metadata_edit_rejects_edit_with_bad_date() {
        let dir = temp_dir();
        let input = dir.path().join("meta.pdf");
        fixture_pdf(&input, &["alpha"]);
        let edit = MetaEdit {
            creation_date: Some("D:20260229".to_string()), // 2026 is not a leap year
            ..Default::default()
        };
        let outcomes = run_paths(&[input], &PdfOp::Metadata(edit), dir.path());
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("invalid PDF date"));
    }

    #[test]
    fn metadata_edit_rejects_empty_edit() {
        let dir = temp_dir();
        let input = dir.path().join("meta.pdf");
        fixture_pdf(&input, &["alpha"]);
        let outcomes = run_paths(&[input], &PdfOp::Metadata(MetaEdit::default()), dir.path());
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
    }

    // ---------- M7: convert ----------

    #[test]
    fn convert_text_marks_pages_and_separates() {
        let dir = temp_dir();
        let input = dir.path().join("convert.pdf");
        // Page 2 carries no text → marker, never OCR.
        fixture_pdf(&input, &["first", "", "third"]);
        let outcomes = run_paths(
            &[input],
            &PdfOp::Convert {
                format: ConvertFormat::Text,
            },
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 3);
        assert!(output.extension().expect("extension") == "txt");
        let text = std::fs::read_to_string(&output).expect("read txt");
        assert!(text.contains("--- Page 1 of 3 ---"));
        assert!(text.contains("first page 1"));
        assert!(text.contains("third page 3"));
        assert!(text.contains("No extractable text on this page"));
        assert!(text.contains("--- Page 2 of 3 ---"));
    }

    #[test]
    fn convert_html_is_valid_escaped_and_utf8() {
        let dir = temp_dir();
        let input = dir.path().join("convert.pdf");
        // A marker whose raw text would need HTML escaping would corrupt the
        // output if we skipped escaping; content markers use plain words and
        // we assert the doc-level strings are structured correctly instead.
        fixture_pdf(&input, &["alpha", "beta"]);
        let outcomes = run_paths(
            &[input],
            &PdfOp::Convert {
                format: ConvertFormat::Html,
            },
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 2);
        assert!(output.extension().expect("extension") == "html");
        let html = std::fs::read_to_string(&output).expect("read html");
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<meta charset=\"utf-8\">"));
        assert!(html.contains("<pre>alpha page 1</pre>"));
        assert!(html.contains("Page 2 of 2</h2>"));
        assert!(html.ends_with("</html>\n"));
        // The escaping helper itself is exercised directly:
        assert_eq!(
            escape_html("<title> & \"x\""),
            "&lt;title&gt; &amp; &quot;x&quot;"
        );
    }

    // ---------- M7: protect / unlock ----------

    #[test]
    fn protect_roundtrip_and_wrong_password_rejection() {
        let dir = temp_dir();
        let input = dir.path().join("plain.pdf");
        fixture_pdf(&input, &["alpha", "beta"]);

        let options = ProtectOptions {
            password: "correct horse".to_string(),
            owner_password: String::new(),
            allow_print: true,
            allow_copy: false,
            allow_modify: false,
        };
        let outcomes = run_paths(&[input], &PdfOp::Protect { options }, dir.path());
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 2);
        assert!(output.to_string_lossy().ends_with("_protected.pdf"));

        // The saved file is AES-256 (V5). lopdf loads the raw object map even
        // without the password, but the document stays encrypted and no page
        // is resolvable — content is inaccessible until authentication.
        let unauthenticated = Document::load(&output).expect("raw load still succeeds");
        assert!(
            unauthenticated.is_encrypted(),
            "the saved file must declare /Encrypt"
        );
        assert!(
            unauthenticated.get_pages().is_empty(),
            "an unauthenticated load must not expose pages"
        );
        let reloaded =
            Document::load_with_options(&output, LoadOptions::with_password("correct horse"))
                .expect("load with correct password");
        assert!(!reloaded.is_encrypted());
        assert_eq!(reloaded.get_pages().len(), 2);

        // The trailer carries real PDF-2.0 encryption parameters.
        let raw = std::fs::read(&output).expect("raw bytes");
        let raw_text = String::from_utf8_lossy(&raw);
        assert!(
            raw_text.contains("/Encrypt"),
            "trailer must declare /Encrypt"
        );
        // lopdf writes dictionary keys without a separating space, the
        // parameters below are the real PDF 2.0 revision-6 AES recipe.
        assert!(raw_text.contains("/Filter/Standard/V 5/R 6"));
        assert!(raw_text.contains("/AESV3"));
        assert!(!raw_text.contains("correct horse"), "no plaintext password");
        assert!(!raw_text.contains("correct horse"), "no plaintext password");
    }

    #[test]
    fn unlock_with_correct_password_and_source_stays_identical() {
        let dir = temp_dir();
        let input = dir.path().join("locked.pdf");
        fixture_pdf(&input, &["alpha"]);

        // Protect first, then unlock.
        let options = ProtectOptions {
            password: "secret".to_string(),
            owner_password: String::new(),
            allow_print: true,
            allow_copy: true,
            allow_modify: true,
        };
        let outcomes = run_paths(&[input], &PdfOp::Protect { options }, dir.path());
        let (protected, _) = expect_single_output(outcomes.first().expect("outcome"));

        let source_before = std::fs::read(&protected).expect("read source");

        let outcomes = run_paths(
            std::slice::from_ref(&protected),
            &PdfOp::Unlock {
                password: "secret".to_string(),
            },
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 1);
        assert!(output.to_string_lossy().ends_with("_unlocked.pdf"));
        assert_eq!(text_of(&output, 1), "alpha page 1\n");
        let reloaded = Document::load(&output).expect("reload without password");
        assert!(!reloaded.is_encrypted());

        // The locked source file was never modified.
        let source_after = std::fs::read(&protected).expect("read source");
        assert_eq!(source_before, source_after);
    }

    #[test]
    fn unlock_rejects_wrong_password_without_leaking_it() {
        let dir = temp_dir();
        let input = dir.path().join("locked.pdf");
        fixture_pdf(&input, &["alpha"]);
        let options = ProtectOptions {
            password: "right-password".to_string(),
            owner_password: String::new(),
            allow_print: true,
            allow_copy: true,
            allow_modify: true,
        };
        let outcomes = run_paths(&[input], &PdfOp::Protect { options }, dir.path());
        let (protected, _) = expect_single_output(outcomes.first().expect("outcome"));

        let outcomes = run_paths(
            std::slice::from_ref(&protected),
            &PdfOp::Unlock {
                password: "WRONG-banana-42".to_string(),
            },
            dir.path(),
        );
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("incorrect password"));
        // Password hygiene: the secret never appears in any message.
        assert!(!error.message.contains("right-password"));
        assert!(!error.message.contains("WRONG-banana-42"));
    }

    #[test]
    fn unlock_rejects_unencrypted_document() {
        let dir = temp_dir();
        let input = dir.path().join("plain.pdf");
        fixture_pdf(&input, &["alpha"]);
        let outcomes = run_paths(
            &[input],
            &PdfOp::Unlock {
                password: "irrelevant".to_string(),
            },
            dir.path(),
        );
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("not password-protected"));
    }

    // ---------- M7: page numbers ----------

    #[test]
    fn page_numbers_stamp_every_page_with_tokens() {
        let dir = temp_dir();
        let input = dir.path().join("pages.pdf");
        fixture_pdf(&input, &["alpha", "beta", "gamma"]);
        let outcomes = run_paths(
            &[input],
            &PdfOp::PageNumbers(PageNumbersOptions {
                format: "- {n} of {total} -".to_string(),
                start: 10,
                font_size: 14,
                position: StampAnchor::BottomCenter,
                margin_pt: 24,
            }),
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 3);
        assert!(output.to_string_lossy().ends_with("_numbered.pdf"));

        // The stamp is real content on each page's stream, with the shared
        // font resource injected exactly once per page dict.
        for page in 1..=3 {
            let text = text_of(&output, page);
            let expected = format!("- {} of 3 -", page + 9);
            assert!(text.contains(&expected), "page {page}: {text:?}");
        }
        let doc = Document::load(&output).expect("reload");
        let page_id = *doc.get_pages().get(&1).expect("page 1");
        let page = doc.get_object(page_id).expect("page object");
        let dict = page.as_dict().expect("page dict");
        let resources = match dict.get(b"Resources") {
            Ok(Object::Dictionary(resources)) => Some(resources),
            _ => None,
        };
        let resources = resources.expect("resources");
        let fonts = resources.get(b"Font").expect("font subdict");
        let fonts = fonts.as_dict().expect("fonts dict");
        assert!(
            fonts.get(STAMP_FONT_RES).is_ok(),
            "stamp font must be registered"
        );
    }

    #[test]
    fn page_numbers_reject_invalid_settings() {
        let dir = temp_dir();
        let input = dir.path().join("pages.pdf");
        fixture_pdf(&input, &["alpha"]);
        let bad = PageNumbersOptions {
            format: "no-token".to_string(),
            start: 1,
            font_size: 12,
            position: StampAnchor::BottomCenter,
            margin_pt: 12,
        };
        let outcomes = run_paths(&[input], &PdfOp::PageNumbers(bad), dir.path());
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert!(error.message.contains("{n}"));
    }

    // ---------- M7: watermark ----------

    #[test]
    fn watermark_text_prepends_stamp_ops() {
        let dir = temp_dir();
        let input = dir.path().join("wm.pdf");
        fixture_pdf(&input, &["alpha"]);
        let outcomes = run_paths(
            &[input],
            &PdfOp::Watermark(WatermarkOptions {
                kind: WatermarkKind::Text,
                text: "CONFIDENTIAL".to_string(),
                image_path: String::new(),
                color: StampColor::Red,
                font_size: 48,
                scale_percent: 100,
                opacity_percent: 50,
                rotation_degrees: 45,
                position: StampAnchor::Center,
                margin_pt: 0,
            }),
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 1);
        assert!(output.to_string_lossy().ends_with("_watermarked.pdf"));

        let doc = Document::load(&output).expect("reload");
        let page_id = *doc.get_pages().get(&1).expect("page 1");
        let content = doc
            .get_page_content_with_limit(page_id, PAGE_DECOMPRESS_LIMIT)
            .expect("page content");
        let content = String::from_utf8_lossy(&content);
        // Prepended: the stamp operators land *before* the original text.
        assert!(content.contains("(CONFIDENTIAL) Tj"));
        assert!(content.contains("0.8 0.05 0.05 rg"), "red fill");
        assert!(content.contains("/OmniTools-G1 gs"), "opacity GS");
        assert!(
            content.contains("/OmniTools-F1 48 Tf"),
            "stamp font: {content}"
        );
        assert!(content.contains("Tm"), "rotation matrix");
        assert!(
            content.find("(CONFIDENTIAL) Tj").expect("stamp")
                < content.find("(alpha page 1) Tj").expect("original"),
            "watermark must render before (under) the page content"
        );
    }

    #[test]
    fn watermark_handles_rotated_page() {
        let dir = temp_dir();
        let input = dir.path().join("wm.pdf");
        fixture_pdf(&input, &["alpha"]);
        // Mark the page /Rotate 90 directly in the fixture.
        let mut doc = Document::load(&input).expect("load fixture");
        let page_id = *doc.get_pages().get(&1).expect("page 1");
        let page = doc.get_object_mut(page_id).expect("page");
        page.as_dict_mut().expect("page dict").set("Rotate", 90_i64);
        doc.save(&input).expect("save rotated fixture");

        let outcomes = run_paths(
            &[input],
            &PdfOp::Watermark(WatermarkOptions {
                kind: WatermarkKind::Text,
                text: "DRAFT".to_string(),
                image_path: String::new(),
                color: StampColor::DarkGray,
                font_size: 48,
                scale_percent: 100,
                opacity_percent: 100,
                rotation_degrees: 0, // upright on the *displayed* page
                position: StampAnchor::Center,
                margin_pt: 0,
            }),
            dir.path(),
        );
        let (output, _) = expect_single_output(outcomes.first().expect("outcome"));
        let doc = Document::load(&output).expect("reload");
        let page_id = *doc.get_pages().get(&1).expect("page 1");
        let content = doc
            .get_page_content_with_limit(page_id, PAGE_DECOMPRESS_LIMIT)
            .expect("page content");
        let content = String::from_utf8_lossy(&content);
        // Page-space Tm must carry the +90 compensation; the two Tm entries
        // both exist (upright compensation is exactly [0 1 -1 0]).
        assert!(
            content.contains("0 1 -1 0"),
            "Tm matrix must compensate /Rotate 90: {content}"
        );
    }

    #[test]
    fn watermark_image_embeds_xobject() {
        let dir = temp_dir();
        let input = dir.path().join("wm.pdf");
        fixture_pdf(&input, &["alpha"]);

        // Build a real 2×2 PNG with the image crate (already a dependency).
        let image_path = dir.path().join("stamp.png");
        {
            let buffer = image::RgbaImage::from_fn(2, 2, |_, _| [255, 0, 0, 255].into());
            buffer
                .save_with_format(&image_path, image::ImageFormat::Png)
                .expect("save png");
        }
        let outcomes = run_paths(
            &[input],
            &PdfOp::Watermark(WatermarkOptions {
                kind: WatermarkKind::Image,
                text: String::new(),
                image_path: image_path.to_string_lossy().to_string(),
                color: StampColor::Red,
                font_size: 48,
                scale_percent: 50,
                opacity_percent: 100,
                rotation_degrees: 0,
                position: StampAnchor::Center,
                margin_pt: 0,
            }),
            dir.path(),
        );
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 1);

        let doc = Document::load(&output).expect("reload");
        let page_id = *doc.get_pages().get(&1).expect("page 1");
        let page = doc.get_object(page_id).expect("page");
        let dict = page.as_dict().expect("page dict");
        let resources = dict
            .get(b"Resources")
            .expect("resources")
            .as_dict()
            .expect("res");
        let xobjects = resources
            .get(b"XObject")
            .expect("xobject subdict")
            .as_dict()
            .expect("xobject dict");
        let reference = xobjects.get(STAMP_XOBJ_RES).expect("stamp image");
        let stream = match reference {
            Object::Reference(id) => match doc.get_object(*id).expect("image object") {
                Object::Stream(stream) => stream,
                other => panic!("expected stream, got {other:?}"),
            },
            Object::Stream(stream) => stream,
            other => panic!("unexpected resource shape, got {other:?}"),
        };
        assert_eq!(
            stream.dict.get(b"Width").ok().and_then(|o| o.as_i64().ok()),
            Some(2),
            "embedded image keeps its pixel width"
        );
        assert_eq!(
            stream
                .dict
                .get(b"Subtype")
                .ok()
                .and_then(|o| o.as_name().ok())
                .map(|name| String::from_utf8_lossy(name).to_string()),
            Some("Image".to_string())
        );
        let content = doc
            .get_page_content_with_limit(page_id, PAGE_DECOMPRESS_LIMIT)
            .expect("content");
        assert!(String::from_utf8_lossy(&content).contains("/OmniTools-I1 Do"));
    }

    #[test]
    fn watermark_rejects_bad_inputs() {
        let dir = temp_dir();
        let input = dir.path().join("wm.pdf");
        fixture_pdf(&input, &["alpha"]);
        let empty_text = WatermarkOptions {
            kind: WatermarkKind::Text,
            text: "   ".to_string(),
            image_path: String::new(),
            color: StampColor::Black,
            font_size: 48,
            scale_percent: 100,
            opacity_percent: 50,
            rotation_degrees: 0,
            position: StampAnchor::Center,
            margin_pt: 0,
        };
        let outcomes = run_paths(&[input], &PdfOp::Watermark(empty_text), dir.path());
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);

        let missing_image = WatermarkOptions {
            kind: WatermarkKind::Image,
            text: String::new(),
            image_path: "Z:\\definitely\\not\\here.png".to_string(),
            color: StampColor::Black,
            font_size: 48,
            scale_percent: 100,
            opacity_percent: 50,
            rotation_degrees: 0,
            position: StampAnchor::Center,
            margin_pt: 0,
        };
        let outcomes = run_paths(
            &[dir.path().join("wm2.pdf")],
            &PdfOp::Watermark(missing_image),
            dir.path(),
        );
        expect_failed(outcomes.first().expect("outcome"));
    }

    // ---------- M7: compress ----------

    #[test]
    fn compress_measures_real_sizes_and_preserves_content() {
        let dir = temp_dir();
        let input = dir.path().join("fat.pdf");
        // A fixture whose page streams are left uncompressed on purpose —
        // structural compression must actually shrink it.
        fixture_pdf(&input, &["alpha", "beta", "gamma"]);
        let before = std::fs::metadata(&input).expect("metadata").len();
        let source_text: Vec<String> = (1..=3).map(|page| text_of(&input, page)).collect();

        let outcomes = run_paths(&[input], &PdfOp::Compress, dir.path());
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 3);
        let after = std::fs::metadata(&output).expect("metadata").len();
        assert!(
            after < before,
            "structural compression must shrink {before} bytes, got {after}"
        );

        // Content survives: same page count and identical extractable text.
        for (page, expected) in source_text.iter().enumerate() {
            let extracted = text_of(&output, page as u32 + 1);
            assert_eq!(extracted, *expected, "page {}", page + 1);
        }
    }

    #[test]
    fn compression_labels_no_gain_honestly() {
        let dir = temp_dir();
        let input = dir.path().join("already-small.pdf");
        fixture_pdf(&input, &["alpha"]);
        // Pre-compress once at the save layer (streams + object streams) so
        // the second run cannot shrink any further.
        {
            let mut doc = Document::load(&input).expect("load fixture");
            doc.prune_objects();
            doc.renumber_objects();
            doc.compress();
            let mut file = std::fs::File::create(&input).expect("truncate");
            doc.save_with_options(
                &mut file,
                SaveOptions {
                    use_object_streams: true,
                    use_xref_streams: true,
                    ..Default::default()
                },
            )
            .expect("pre-compressed save");
        }
        let before = std::fs::metadata(&input).expect("metadata").len();

        let outcomes = run_paths(&[input], &PdfOp::Compress, dir.path());
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 1);
        let after = std::fs::metadata(&output).expect("metadata").len();
        let label = match outcomes.first().expect("outcome") {
            PdfOutcome::Completed { outputs, .. } => outputs[0].label.clone(),
            other => panic!("expected completed, got {other:?}"),
        };
        if after >= before {
            assert!(
                label.contains("no structural savings") || label.contains("no size change"),
                "honest label required, got: {label}"
            );
        } else {
            assert!(
                label.contains("smaller"),
                "shrinking run must say so: {label}"
            );
        }
    }

    // ---------- M7: repair ----------

    #[test]
    fn repair_makes_a_verified_copy_of_a_healthy_file() {
        let dir = temp_dir();
        let input = dir.path().join("fine.pdf");
        fixture_pdf(&input, &["alpha"]);
        let source_before = std::fs::read(&input).expect("read");

        let outcomes = run_paths(std::slice::from_ref(&input), &PdfOp::Repair, dir.path());
        let (output, page_count) = expect_single_output(outcomes.first().expect("outcome"));
        assert_eq!(page_count, 1);
        let entry = match outcomes.first().expect("outcome") {
            PdfOutcome::Completed { outputs, .. } => outputs[0].clone(),
            other => panic!("expected completed, got {other:?}"),
        };
        assert!(
            entry.label.contains("experimental repair") && entry.label.contains("loaded cleanly"),
            "honest label for healthy files, got: {}",
            entry.label
        );
        assert_eq!(text_of(&output, 1), "alpha page 1\n");

        // Copy-first: the source file is byte-identical after the repair.
        let source_after = std::fs::read(&input).expect("read");
        assert_eq!(source_before, source_after);
    }

    #[test]
    fn repair_fails_honestly_on_undecodable_bytes() {
        let dir = temp_dir();
        let input = dir.path().join("hopeless.pdf");
        std::fs::write(&input, b"definitely not a pdf file at all").expect("write garbage");
        let source_before = std::fs::read(&input).expect("read");

        let outcomes = run_paths(std::slice::from_ref(&input), &PdfOp::Repair, dir.path());
        let error = expect_failed(outcomes.first().expect("outcome"));
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(
            error.message.contains("repair failed"),
            "both attempts must be disclosed: {}",
            error.message
        );
        // Source untouched even on total failure.
        assert_eq!(std::fs::read(&input).expect("read"), source_before);
    }

    #[test]
    fn repair_recovers_a_broken_cross_reference_table() {
        let dir = temp_dir();
        let input = dir.path().join("damaged.pdf");
        fixture_pdf(&input, &["alpha"]);
        // Corrupt the xref table region: replace the byte range that holds
        // the offset table with nonsense so lenient loading must recover.
        let mut bytes = std::fs::read(&input).expect("read fixture");
        let mangled = bytes
            .windows(4)
            .position(|window| window == b"xref")
            .expect("fixture must contain an xref table");
        for byte in bytes.iter_mut().skip(mangled) {
            if *byte != b'\n' {
                *byte = b'0';
            }
        }
        std::fs::write(&input, &bytes).expect("write damaged fixture");

        let outcomes = run_paths(std::slice::from_ref(&input), &PdfOp::Repair, dir.path());
        let (output, _) = expect_single_output(outcomes.first().expect("outcome"));
        // Whether recovery described itself as offset correction or a
        // rebuild, the copy must exist and either fail honestly above or
        // carry the page back.
        let reloaded = Document::load(&output);
        match reloaded {
            Ok(doc) => assert_eq!(doc.get_pages().len(), 1),
            Err(_) => panic!("damaged-but-recoverable fixture must not fail silently"),
        }
    }

    // ---------- M7: metadata inspector read path ----------

    #[test]
    fn read_metadata_reports_fields_and_encryption_flag() {
        let dir = temp_dir();
        let input = dir.path().join("info.pdf");
        fixture_pdf(&input, &["alpha"]);
        {
            let mut doc = Document::load(&input).expect("load fixture");
            let mut info = Dictionary::new();
            info.set("Title", Object::string_literal(b"Inspect Me"));
            info.set("CreationDate", Object::string_literal(b"D:20260109"));
            let info_id = doc.add_object(info);
            doc.trailer.set("Info", Object::Reference(info_id));
            doc.save(&input).expect("save");
        }
        let view = read_metadata(&input).expect("read_metadata");
        assert_eq!(view.page_count, 1);
        assert!(!view.encrypted);
        assert_eq!(view.title.as_deref(), Some("Inspect Me"));
        assert_eq!(view.creation_date.as_deref(), Some("D:20260109"));
        assert_eq!(view.author, None);

        let options = ProtectOptions {
            password: "secret".to_string(),
            owner_password: String::new(),
            allow_print: true,
            allow_copy: true,
            allow_modify: true,
        };
        let outcomes = run_paths(
            std::slice::from_ref(&input),
            &PdfOp::Protect { options },
            dir.path(),
        );
        let (output, _) = expect_single_output(outcomes.first().expect("outcome"));
        let view = read_metadata(&output).expect("metadata of protected doc");
        assert!(view.encrypted, "the encrypted flag must surface to the UI");
    }
}
