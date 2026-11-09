//! Pure PDF page operations — merge, split, extract, rotate, reorder.
//!
//! Follows the `imaging.rs` architecture contract: no Tauri types, honest
//! per-file errors, cancellation checkpoints, bounded worker pool, and
//! staged (temp) outputs. Test fixture PDFs are generated here through
//! `lopdf` itself — no committed binaries (PLAN M6 verification note).
//!
//! Engine: `lopdf` (MIT, pure Rust) — object/page surgery only. Encrypted
//! documents are rejected honestly; render-based work stays behind the
//! pdfium evaluation gate (Section 6.4) and is NOT in this module.

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use lopdf::{Dictionary, Document, Object, ObjectId};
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

/// The page operation for a whole batch. Wire shape (serde): the object is
/// `{"op": "split", "ranges": "1-3,5", "mode": "range"}` etc.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PdfOp {
    Split { ranges: String, mode: SplitMode },
    Extract { pages: String },
    Rotate { degrees: i16, pages: String },
    Reorder { order: String },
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

fn map_load_error(path: &Path, error: lopdf::Error) -> AppError {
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

/// Processes one file: load → apply the operation → stage the output(s).
/// Page-selection specs are parsed per file against its real page count, so
/// open-ended ranges (`8-`) close exactly at each document's last page.
/// Cancellation checkpoints sit before load and before each write.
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
            let content = format!("BT /F1 12 Tf 72 720 Td ({marker} page {}) Tj ET", index + 1);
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
}
