//! Offline office-document ↔ PDF conversion (M8).
//!
//! Engine: a **system-installed LibreOffice**, detected at runtime and driven
//! through a thin `std::process` shell. LibreOffice is MPL-2.0 — outside the
//! preferred permissive dependency set — so it is deliberately **not bundled**
//! and never a Cargo dependency. Missing engine = honest per-file error, no
//! crash and no fake result.
//!
//! Architecture follows `pdfops.rs` / `imaging.rs`: no Tauri types, staged
//! (temp) outputs, cancellation checkpoints, sequential execution (LibreOffice
//! locks a profile, so parallel workers would contend), and an injectable
//! [`ConversionInvoker`] so unit tests never need the real engine.
//!
//! Scope is grouped by direction — one tool per direction, never one per
//! format pair:
//! - [`DocOp::OfficeToPdf`] — Word/Excel/PowerPoint/ODF/RTF/TXT/HTML → PDF.
//! - [`DocOp::PdfToWord`] — PDF → DOCX, native text layer only, best-effort
//!   layout. Scanned/image-only PDFs are refused with OCR guidance; this
//!   module never OCRs silently.

use crate::error::{AppError, AppErrorCode};
use crate::processing::pdfops::load_document;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Input formats for Office → PDF. Kept in one place; the backend is the
/// authoritative validator even though the dialog also filters by extension.
pub const OFFICE_INPUT_EXTENSIONS: &[&str] = &[
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "html", "htm",
];

/// Input formats for PDF → Word.
pub const PDF_INPUT_EXTENSIONS: &[&str] = &["pdf"];

/// LibreOffice's PDF import filter. Without it the PDF is opened by Draw,
/// which fragments text instead of reconstructing a Writer document.
const PDF_IMPORT_FILTER: &str = "writer_pdf_import";

/// DOCX export filter name understood by `--convert-to`.
const DOCX_EXPORT: &str = "docx:MS Word 2007 XML";

/// Hard bound per file. LibreOffice usually finishes in seconds; this exists
/// so a stuck engine can never wedge the app forever.
pub const CONVERSION_TIMEOUT: Duration = Duration::from_secs(180);

/// Version probes must be quick — a candidate that hangs is not usable.
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// Same page-content decompression bound `pdfops.rs` uses for text work.
const PAGE_DECOMPRESS_LIMIT: usize = 32 * 1024 * 1024;

/// Unique staged-file ids across every batch in this process.
static STAGED_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_staged_id() -> String {
    let n = STAGED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("staged-doc-{n}")
}

// ---------- operation model (wire) ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocOp {
    OfficeToPdf,
    PdfToWord,
}

impl DocOp {
    pub fn input_extensions(self) -> &'static [&'static str] {
        match self {
            DocOp::OfficeToPdf => OFFICE_INPUT_EXTENSIONS,
            DocOp::PdfToWord => PDF_INPUT_EXTENSIONS,
        }
    }

    pub fn output_extension(self) -> &'static str {
        match self {
            DocOp::OfficeToPdf => "pdf",
            DocOp::PdfToWord => "docx",
        }
    }

    /// Human direction used in error messages and output labels.
    pub fn label(self) -> &'static str {
        match self {
            DocOp::OfficeToPdf => "Office → PDF",
            DocOp::PdfToWord => "PDF → Word",
        }
    }

    fn target(self) -> DocTarget {
        match self {
            DocOp::OfficeToPdf => DocTarget::Pdf,
            DocOp::PdfToWord => DocTarget::Docx,
        }
    }
}

/// What the engine must produce for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocTarget {
    Pdf,
    Docx,
}

impl DocTarget {
    fn export_filter(self) -> &'static str {
        match self {
            DocTarget::Pdf => "pdf",
            DocTarget::Docx => DOCX_EXPORT,
        }
    }
}
// ---------- outcome model (wire, mirrors PdfOutcome) ----------

/// One staged output of a completed file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocOutputEntry {
    pub staged_file_id: String,
    pub output_path: PathBuf,
    pub label: String,
    /// Page count for PDFs; `0` for DOCX (a Word file has no fixed pages).
    pub page_count: u32,
}

/// Terminal outcome per input path, order-preserving. `kind` is the wire
/// discriminator the frontend switches on (same contract as `PdfOutcome`).
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum DocOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        path: PathBuf,
        outputs: Vec<DocOutputEntry>,
    },
    #[serde(rename_all = "camelCase")]
    Failed { path: PathBuf, error: AppError },
    #[serde(rename_all = "camelCase")]
    Canceled { path: PathBuf },
}

/// Engine availability returned by `docs_engine_info`. A missing engine is
/// information, not a command failure — the UI renders an honest banner.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocEngineInfo {
    pub available: bool,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
    pub message: Option<String>,
}

impl DocEngineInfo {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            available: false,
            path: None,
            version: None,
            message: Some(message.into()),
        }
    }
}

// ---------- engine abstraction ----------

/// Per-file hook pair, same shape as `PdfHooks` (Tauri event emission lives in
/// `commands/docs.rs`, never here).
pub type DocsStartedHook = Arc<dyn Fn(usize, &Path) + Send + Sync>;
pub type DocsFinishedHook = Arc<dyn Fn(usize, &Path, &DocOutcome) + Send + Sync>;

pub struct DocHooks {
    pub on_started: DocsStartedHook,
    pub on_finished: DocsFinishedHook,
}

/// One engine invocation. Tests substitute a fake that writes fixture files,
/// so the pure batch logic is fully testable without LibreOffice installed.
pub trait ConversionInvoker: Send + Sync {
    fn convert(
        &self,
        input: &Path,
        output_dir: &Path,
        target: DocTarget,
        profile_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), AppError>;
}

/// A detected, version-probed LibreOffice executable.
#[derive(Debug, Clone)]
pub struct SofOfficeEngine {
    path: PathBuf,
    version: String,
}

impl SofOfficeEngine {
    /// Finds a usable LibreOffice installation.
    ///
    /// Search order: explicit `OMNITOOLS_SOFFICE_PATH` (authoritative when
    /// set), then `PATH`, then standard install locations. Every candidate is
    /// probed with `--version`; merely existing on disk is not enough.
    pub fn discover() -> Result<Self, AppError> {
        let candidates = engine_candidates()?;
        let mut failures: Vec<String> = Vec::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();

        for candidate in candidates {
            if !seen.insert(candidate.clone()) {
                continue;
            }
            if !candidate.is_file() {
                failures.push(format!("{} (not found)", candidate.display()));
                continue;
            }
            match probe_engine(&candidate) {
                Ok(version) => {
                    return Ok(Self {
                        path: candidate,
                        version,
                    });
                }
                Err(error) => failures.push(format!("{} ({})", candidate.display(), error.message)),
            }
        }

        let detail = if failures.is_empty() {
            String::from("no candidate locations were found")
        } else {
            format!("tried {}", failures.join("; "))
        };
        Err(AppError::new(
            AppErrorCode::NotFound,
            format!(
                "LibreOffice was not found. Office conversion needs a local LibreOffice installation \
                 (it is not bundled). Install LibreOffice and reopen this tool, or set \
                 OMNITOOLS_SOFFICE_PATH to the soffice executable. {detail}"
            ),
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn info(&self) -> DocEngineInfo {
        DocEngineInfo {
            available: true,
            path: Some(self.path().to_path_buf()),
            version: Some(self.version().to_string()),
            message: None,
        }
    }
}

impl ConversionInvoker for SofOfficeEngine {
    fn convert(
        &self,
        input: &Path,
        output_dir: &Path,
        target: DocTarget,
        profile_dir: &Path,
        cancel: &AtomicBool,
    ) -> Result<(), AppError> {
        let mut command = engine_command(&self.path);
        for arg in conversion_args(input, output_dir, target, profile_dir) {
            command.arg(arg);
        }
        let result = run_command(command, CONVERSION_TIMEOUT, Some(cancel), None)?;
        if !result.status.success() {
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "LibreOffice exited with {} while converting {}. The file may be corrupt or \
                     use a format this LibreOffice version cannot import.",
                    result.status,
                    input.display()
                ),
            ));
        }
        Ok(())
    }
}

/// Full argument list for one conversion. Kept pure so the exact CLI contract
/// (especially the PDF import filter) is unit-tested.
fn conversion_args(
    input: &Path,
    output_dir: &Path,
    target: DocTarget,
    profile_dir: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "--headless".into(),
        "--norestore".into(),
        "--invisible".into(),
        "--nologo".into(),
        "--nodefault".into(),
        "--nofirststartwizard".into(),
        format!(
            "-env:UserInstallation={}",
            user_installation_url(profile_dir)
        )
        .into(),
    ];
    if target == DocTarget::Docx {
        args.push(format!("--infilter={PDF_IMPORT_FILTER}").into());
    }
    args.push("--convert-to".into());
    args.push(target.export_filter().into());
    args.push("--outdir".into());
    args.push(output_dir.as_os_str().to_owned());
    args.push(input.as_os_str().to_owned());
    args
}

/// `-env:UserInstallation` needs a file URL. Windows paths use forward
/// slashes and the `file:///C:/…` form; Unix uses `file:///tmp/…`.
fn user_installation_url(profile_dir: &Path) -> String {
    let text = profile_dir.to_string_lossy();
    #[cfg(windows)]
    {
        format!("file:///{}", text.replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        format!("file://{text}")
    }
}

fn engine_command(program: &Path) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new(program);
        // CREATE_NO_WINDOW: headless conversion must never flash a console.
        command.creation_flags(0x0800_0000);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

// ---------- discovery ----------

fn engine_candidates() -> Result<Vec<PathBuf>, AppError> {
    if let Some(raw) = std::env::var_os("OMNITOOLS_SOFFICE_PATH") {
        let path = PathBuf::from(raw);
        if path.as_os_str().is_empty() {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                "OMNITOOLS_SOFFICE_PATH is set but empty",
            ));
        }
        return Ok(vec![path]);
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in executable_names() {
                candidates.push(dir.join(name));
            }
        }
    }
    candidates.extend(standard_candidates());
    Ok(candidates)
}

fn executable_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        // `soffice.com` is the console host and reliably prints `--version`;
        // the GUI `.exe` remains a working fallback.
        &["soffice.com", "soffice.exe"]
    }
    #[cfg(not(windows))]
    {
        &["soffice", "libreoffice"]
    }
}

#[cfg(windows)]
fn standard_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        let Some(dir) = std::env::var_os(var) else {
            continue;
        };
        for name in executable_names() {
            candidates.push(
                PathBuf::from(&dir)
                    .join("LibreOffice")
                    .join("program")
                    .join(name),
            );
        }
    }
    candidates
}

#[cfg(not(windows))]
fn standard_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for base in ["/usr/bin", "/usr/local/bin", "/snap/bin"] {
        for name in executable_names() {
            candidates.push(PathBuf::from(base).join(name));
        }
    }
    candidates.push(PathBuf::from("/opt/libreoffice/program/soffice"));
    // Debian/Ubuntu tarballs and some distros install versioned /opt dirs.
    if let Ok(entries) = std::fs::read_dir("/opt") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy().to_ascii_lowercase();
            if name.starts_with("libreoffice") {
                candidates.push(entry.path().join("program").join("soffice"));
            }
        }
    }
    candidates
}

fn probe_engine(path: &Path) -> Result<String, AppError> {
    let probe_dir = tempfile::tempdir()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("temp dir: {error}")))?;
    let profile = probe_dir.path().join("profile");
    std::fs::create_dir_all(&profile)
        .map_err(|error| AppError::from_io_with_path(&error, &profile))?;

    let mut command = engine_command(path);
    command.arg("--version").arg(format!(
        "-env:UserInstallation={}",
        user_installation_url(&profile)
    ));
    let result = run_command(command, VERSION_TIMEOUT, None, Some(probe_dir.path()))?;

    if !result.status.success() {
        return Err(AppError::new(
            AppErrorCode::Io,
            format!("--version probe failed with {}", result.status),
        ));
    }
    let mut lines: Vec<&str> = result
        .stdout
        .lines()
        .chain(result.stderr.lines())
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let version = lines
        .iter()
        .position(|line| line.to_ascii_lowercase().contains("libreoffice"))
        .map(|index| lines.remove(index).to_string())
        .or_else(|| lines.first().map(|line| (*line).to_string()))
        .unwrap_or_else(|| String::from("LibreOffice (version output unavailable)"));
    Ok(version)
}

// ---------- process execution (timeout + cancellation) ----------

struct ProcessResult {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Spawns and polls a process so cancellation and timeouts are real:
/// a stuck engine is killed, never waited on forever. Output is captured to
/// files (not pipes) to avoid pipe-buffer deadlocks from child processes that
/// inherit handles.
fn run_command(
    mut command: Command,
    timeout: Duration,
    cancel: Option<&AtomicBool>,
    capture_dir: Option<&Path>,
) -> Result<ProcessResult, AppError> {
    let program = command.get_program().to_string_lossy().into_owned();

    let capture = match capture_dir {
        Some(dir) => {
            let stdout_path = dir.join("stdout.log");
            let stderr_path = dir.join("stderr.log");
            let stdout = File::create(&stdout_path)
                .map_err(|error| AppError::from_io_with_path(&error, &stdout_path))?;
            let stderr = File::create(&stderr_path)
                .map_err(|error| AppError::from_io_with_path(&error, &stderr_path))?;
            command
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr));
            Some((stdout_path, stderr_path))
        }
        None => {
            command.stdout(Stdio::null()).stderr(Stdio::null());
            None
        }
    };

    let mut child = command.spawn().map_err(|error| {
        let mapped = AppError::from_io_with_path(&error, Path::new(&program));
        AppError::new(
            mapped.code,
            format!("could not start LibreOffice at {program}: {error}"),
        )
    })?;

    let started = Instant::now();
    loop {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(AppError::new(
                    AppErrorCode::Io,
                    format!("could not wait for LibreOffice at {program}: {error}"),
                ));
            }
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "LibreOffice did not finish within {} seconds — the file may be too large \
                     or the engine may be stuck",
                    timeout.as_secs()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let status = child.wait().map_err(|error| {
        AppError::new(
            AppErrorCode::Io,
            format!("could not collect LibreOffice's exit status: {error}"),
        )
    })?;

    let (stdout, stderr) = match capture {
        Some((stdout_path, stderr_path)) => (
            std::fs::read_to_string(stdout_path).unwrap_or_default(),
            std::fs::read_to_string(stderr_path).unwrap_or_default(),
        ),
        None => (String::new(), String::new()),
    };
    Ok(ProcessResult {
        status,
        stdout,
        stderr,
    })
}

// ---------- batch runner ----------

/// Converts every input sequentially. Per-file failures never abort the batch;
/// once cancellation is requested, pending files and the in-flight file become
/// `Canceled` — completed/failed files keep their state.
pub fn docs_batch(
    paths: &[PathBuf],
    output_dir: &Path,
    op: DocOp,
    engine: &dyn ConversionInvoker,
    cancel: Arc<AtomicBool>,
    hooks: Arc<DocHooks>,
) -> Vec<DocOutcome> {
    if paths.is_empty() {
        return Vec::new();
    }

    let total = paths.len();
    let stems = assign_output_stems(paths);
    let mut slots: Vec<Option<DocOutcome>> = vec![None; total];

    for (index, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let outcome = DocOutcome::Canceled { path: path.clone() };
            slots[index] = Some(outcome.clone());
            (hooks.on_finished)(index, path, &outcome);
            continue;
        }

        (hooks.on_started)(index, path);
        let outcome = run_one(path, output_dir, &stems[index], op, engine, &cancel);
        slots[index] = Some(outcome.clone());
        (hooks.on_finished)(index, path, &outcome);
    }

    slots
        .into_iter()
        .zip(paths.iter())
        .map(|(slot, path)| {
            slot.unwrap_or_else(|| DocOutcome::Failed {
                path: path.clone(),
                error: AppError::new(
                    AppErrorCode::Io,
                    "internal error: the batch produced no outcome for this file",
                ),
            })
        })
        .collect()
}

fn run_one(
    path: &Path,
    output_dir: &Path,
    stem: &str,
    op: DocOp,
    engine: &dyn ConversionInvoker,
    cancel: &AtomicBool,
) -> DocOutcome {
    match convert_one(path, output_dir, stem, op, engine, cancel) {
        Ok((output_path, page_count)) => {
            let label = match op {
                DocOp::OfficeToPdf => format!(
                    "PDF · {page_count} page{}",
                    if page_count == 1 { "" } else { "s" }
                ),
                DocOp::PdfToWord => String::from("Word document · best-effort layout"),
            };
            DocOutcome::Completed {
                path: path.to_path_buf(),
                outputs: vec![DocOutputEntry {
                    staged_file_id: next_staged_id(),
                    output_path,
                    label,
                    page_count,
                }],
            }
        }
        Err(error) if error.code == AppErrorCode::Canceled || cancel.load(Ordering::Relaxed) => {
            DocOutcome::Canceled {
                path: path.to_path_buf(),
            }
        }
        Err(error) => DocOutcome::Failed {
            path: path.to_path_buf(),
            error,
        },
    }
}

fn convert_one(
    path: &Path,
    output_dir: &Path,
    stem: &str,
    op: DocOp,
    engine: &dyn ConversionInvoker,
    cancel: &AtomicBool,
) -> Result<(PathBuf, u32), AppError> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !op.input_extensions().contains(&extension.as_str()) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: not a {} input — supported formats: {}",
                path.display(),
                op.label(),
                op.input_extensions().join(", ")
            ),
        ));
    }

    // PDF text layer preflight: never hand a scanned PDF to Writer pretending
    // it can be reconstructed, and never OCR silently.
    if op == DocOp::PdfToWord {
        ensure_pdf_has_text_layer(path, cancel)?;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let work_dir = output_dir.join(format!(".omnitools-work-{stem}"));
    let input_dir = work_dir.join("input");
    let out_dir = work_dir.join("out");
    let profile_dir = work_dir.join("profile");
    for dir in [&input_dir, &out_dir, &profile_dir] {
        std::fs::create_dir_all(dir).map_err(|error| AppError::from_io_with_path(&error, dir))?;
    }
    let _cleanup = WorkDirGuard(work_dir.clone());

    // Copy under the collision-safe output stem: LibreOffice derives the
    // output name from the input name, and the source is only ever read.
    let copied_input = input_dir.join(format!("{stem}.{extension}"));
    std::fs::copy(path, &copied_input)
        .map_err(|error| AppError::from_io_with_path(&error, path))?;

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    engine.convert(&copied_input, &out_dir, op.target(), &profile_dir, cancel)?;

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let built = out_dir.join(format!("{stem}.{}", op.output_extension()));
    let (page_count, file_name) = match op {
        DocOp::OfficeToPdf => {
            let pages = validate_pdf_output(&built)?;
            (pages, format!("{stem}.pdf"))
        }
        DocOp::PdfToWord => {
            validate_docx_output(&built)?;
            (0, format!("{stem}.docx"))
        }
    };

    let final_path = output_dir.join(file_name);
    std::fs::rename(&built, &final_path)
        .map_err(|error| AppError::from_io_with_path(&error, &final_path))?;
    Ok((final_path, page_count))
}

/// Removes a per-job working directory (copied input, LibreOffice profile,
/// intermediate output) on every exit path. Best-effort: a failed removal
/// never turns a completed conversion into a failure; the batch staging
/// `TempDir` purges everything when the app exits.
struct WorkDirGuard(PathBuf);

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Refuses PDFs without a native text layer. `lopdf` is used only to read the
/// existing text; no rendering and no OCR happen here.
fn ensure_pdf_has_text_layer(path: &Path, cancel: &AtomicBool) -> Result<(), AppError> {
    let document = load_document(path)?;
    let mut unreadable_pages = 0usize;
    for page in document.get_pages().keys() {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        for chunk in document.extract_text_chunks_with_limit(&[*page], PAGE_DECOMPRESS_LIMIT) {
            match chunk {
                Ok(text) if !text.trim().is_empty() => return Ok(()),
                Ok(_) => {}
                Err(_) => unreadable_pages += 1,
            }
        }
    }

    if unreadable_pages > 0 {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: the PDF text layer could not be read ({unreadable_pages} page(s) exceeded \
                 the safety limit or failed to decompress)",
                path.display()
            ),
        ));
    }
    Err(AppError::new(
        AppErrorCode::InvalidInput,
        format!(
            "{}: no extractable text layer — this looks like a scanned or image-only PDF. \
             OmniTools will not silently OCR it. Run OCR on the document first, then convert \
             the resulting text-based PDF.",
            path.display()
        ),
    ))
}

fn validate_pdf_output(path: &Path) -> Result<u32, AppError> {
    if !path.is_file() {
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "LibreOffice reported success but produced no PDF at {}",
                path.display()
            ),
        ));
    }
    let document = load_document(path).map_err(|error| {
        AppError::new(
            error.code,
            format!(
                "LibreOffice produced a PDF OmniTools cannot read: {}",
                error.message
            ),
        )
    })?;
    let pages = document.get_pages().len() as u32;
    if pages == 0 {
        return Err(AppError::new(
            AppErrorCode::Io,
            "the produced PDF has no pages",
        ));
    }
    Ok(pages)
}

fn validate_docx_output(path: &Path) -> Result<(), AppError> {
    let metadata = std::fs::metadata(path).map_err(|error| {
        AppError::new(
            AppErrorCode::Io,
            format!(
                "LibreOffice reported success but produced no Word document at {}: {error}",
                path.display()
            ),
        )
    })?;
    if metadata.len() < 4 {
        return Err(AppError::new(
            AppErrorCode::Io,
            "the produced Word document is empty",
        ));
    }
    let mut file = File::open(path).map_err(|error| AppError::from_io_with_path(&error, path))?;
    let mut magic = [0u8; 2];
    file.read_exact(&mut magic)
        .map_err(|error| AppError::from_io_with_path(&error, path))?;
    if &magic != b"PK" {
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "the produced Word document is not a valid DOCX archive (missing PK signature): {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

// ---------- naming ----------

/// Assigns unique, filesystem-safe output stems. Collisions are grouped
/// case-insensitively (Windows FS) and suffixed `_1`, `_2`, … exactly like the
/// PDF batch runner.
fn assign_output_stems(paths: &[PathBuf]) -> Vec<String> {
    let mut used: BTreeMap<String, u32> = BTreeMap::new();
    paths
        .iter()
        .map(|path| {
            let raw = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("document");
            let stem = sanitize_stem(raw);
            let key = stem.to_lowercase();
            let taken = used.entry(key).or_insert(0);
            let suffix = if *taken == 0 {
                String::new()
            } else {
                format!("_{taken}")
            };
            *taken += 1;
            format!("{stem}{suffix}")
        })
        .collect()
}

/// Removes characters Windows forbids in file names and neutralizes reserved
/// device names. Normal document names pass through unchanged.
fn sanitize_stem(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    for character in raw.chars() {
        if character.is_control()
            || matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            )
        {
            cleaned.push('_');
        } else {
            cleaned.push(character);
        }
    }
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    let mut stem: String = trimmed.chars().take(120).collect();
    if stem.is_empty() {
        return String::from("document");
    }

    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem.insert(0, '_');
    }
    stem
}

// Re-exported for the thin command shell so it can turn a discovery failure
// into the same serializable info shape without duplicating wording.
impl From<AppError> for DocEngineInfo {
    fn from(error: AppError) -> Self {
        DocEngineInfo::unavailable(error.message)
    }
}

// ---------- tests ----------

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::{Dictionary, Document, Object, ObjectId};
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    // ---------- fixture helpers (generated via lopdf, no binaries) ----------

    fn add_object(doc: &mut Document, object: Object) -> ObjectId {
        doc.max_id += 1;
        let id: ObjectId = (doc.max_id, 0);
        doc.objects.insert(id, object);
        id
    }

    /// Minimal valid PDF. Empty markers model scanned pages (graphics only);
    /// non-empty markers carry a real `Tj` text operator.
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

        let mut page_ids = Vec::with_capacity(page_markers.len());
        for (index, marker) in page_markers.iter().enumerate() {
            let content = if marker.trim().is_empty() {
                "q 1 0 0 RG 100 100 200 200 re S Q".to_string()
            } else {
                format!("BT /F1 12 Tf 72 720 Td ({marker} page {}) Tj ET", index + 1)
            };
            let stream = lopdf::Stream::new(Dictionary::new(), content.into_bytes());
            let content_id = add_object(&mut doc, Object::Stream(stream));

            let mut fonts = Dictionary::new();
            fonts.set("F1", Object::Reference(font_id));
            let mut resources = Dictionary::new();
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
            page_ids.push(add_object(&mut doc, Object::Dictionary(page)));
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
            page.as_dict_mut()
                .expect("page dict")
                .set("Parent", Object::Reference(pages_id));
        }

        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::from("Catalog".to_string()));
        catalog.set("Pages", Object::Reference(pages_id));
        let catalog_id = add_object(&mut doc, Object::Dictionary(catalog));
        doc.trailer.set("Root", Object::Reference(catalog_id));
        doc.save(path).expect("save fixture pdf");
    }

    fn write_file(path: &Path, contents: &[u8]) {
        std::fs::write(path, contents).expect("write fixture file");
    }

    // ---------- engine fakes ----------

    enum FakeMode {
        WritePdf,
        WriteDocx,
        WriteNothing,
        Fail,
    }

    struct FakeEngine {
        mode: FakeMode,
        calls: AtomicUsize,
    }

    impl FakeEngine {
        fn new(mode: FakeMode) -> Self {
            Self {
                mode,
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl ConversionInvoker for FakeEngine {
        fn convert(
            &self,
            input: &Path,
            output_dir: &Path,
            target: DocTarget,
            _profile_dir: &Path,
            _cancel: &AtomicBool,
        ) -> Result<(), AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let stem = input
                .file_stem()
                .and_then(|value| value.to_str())
                .expect("input stem");
            match self.mode {
                FakeMode::WritePdf => {
                    assert_eq!(target, DocTarget::Pdf);
                    fixture_pdf(&output_dir.join(format!("{stem}.pdf")), &["one", "two"]);
                    Ok(())
                }
                FakeMode::WriteDocx => {
                    assert_eq!(target, DocTarget::Docx);
                    write_file(
                        &output_dir.join(format!("{stem}.docx")),
                        b"PK\x03\x04fake-minimal-docx",
                    );
                    Ok(())
                }
                FakeMode::WriteNothing => Ok(()),
                FakeMode::Fail => Err(AppError::new(
                    AppErrorCode::Io,
                    "the fake engine failed on purpose",
                )),
            }
        }
    }

    fn hooks() -> (Arc<DocHooks>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let started_clone = Arc::clone(&started);
        let finished_clone = Arc::clone(&finished);
        (
            Arc::new(DocHooks {
                on_started: Arc::new(move |_, _| {
                    started_clone.fetch_add(1, Ordering::Relaxed);
                }),
                on_finished: Arc::new(move |_, _, _| {
                    finished_clone.fetch_add(1, Ordering::Relaxed);
                }),
            }),
            started,
            finished,
        )
    }

    fn run(
        engine: &dyn ConversionInvoker,
        op: DocOp,
        paths: &[PathBuf],
        cancel: Arc<AtomicBool>,
    ) -> (
        Vec<DocOutcome>,
        tempfile::TempDir,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let staging = tempfile::tempdir().expect("staging");
        let (hooks, started, finished) = hooks();
        let outcomes = docs_batch(paths, staging.path(), op, engine, cancel, hooks);
        (outcomes, staging, started, finished)
    }

    // ---------- format matrix ----------

    #[test]
    fn office_to_pdf_advertises_the_full_planned_matrix() {
        for extension in [
            "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "html",
            "htm",
        ] {
            assert!(
                DocOp::OfficeToPdf.input_extensions().contains(&extension),
                "missing office extension: {extension}"
            );
        }
        assert_eq!(DocOp::OfficeToPdf.output_extension(), "pdf");
        assert_eq!(DocOp::PdfToWord.input_extensions(), &["pdf"]);
        assert_eq!(DocOp::PdfToWord.output_extension(), "docx");
    }

    // ---------- naming ----------

    #[test]
    fn output_stems_are_unique_case_insensitively() {
        let stems = assign_output_stems(&[
            PathBuf::from("C:/docs/Report.docx"),
            PathBuf::from("C:/other/report.docx"),
            PathBuf::from("C:/other/REPORT.xlsx"),
        ]);
        assert_eq!(stems, vec!["Report", "report_1", "REPORT_2"]);
    }

    #[test]
    fn sanitize_stem_neutralizes_illegal_and_reserved_names() {
        assert_eq!(sanitize_stem("a<b>c:d"), "a_b_c_d");
        assert_eq!(sanitize_stem("CON"), "_CON");
        assert_eq!(sanitize_stem("lpt9"), "_lpt9");
        assert_eq!(sanitize_stem("  .  "), "document");
        assert_eq!(sanitize_stem("normal report"), "normal report");
    }

    #[test]
    fn user_installation_url_is_a_file_url() {
        #[cfg(windows)]
        let (path, expected) = (Path::new(r"C:\Temp\profile"), "file:///C:/Temp/profile");
        #[cfg(not(windows))]
        let (path, expected) = (Path::new("/tmp/profile"), "file:///tmp/profile");
        assert_eq!(user_installation_url(path), expected);
    }

    // ---------- CLI contract ----------

    #[test]
    fn pdf_to_word_arguments_request_the_writer_pdf_import_filter() {
        let args = conversion_args(
            Path::new("/tmp/input.pdf"),
            Path::new("/tmp/out"),
            DocTarget::Docx,
            Path::new("/tmp/profile"),
        );
        let args: Vec<String> = args
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--infilter=writer_pdf_import"));
        let convert_index = args
            .iter()
            .position(|arg| arg == "--convert-to")
            .expect("--convert-to present");
        assert_eq!(args[convert_index + 1], "docx:MS Word 2007 XML");
        assert_eq!(args.last().map(String::as_str), Some("/tmp/input.pdf"));
    }

    #[test]
    fn office_to_pdf_arguments_do_not_use_the_pdf_import_filter() {
        let args = conversion_args(
            Path::new("/tmp/input.docx"),
            Path::new("/tmp/out"),
            DocTarget::Pdf,
            Path::new("/tmp/profile"),
        );
        let args: Vec<String> = args
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|arg| arg.contains("writer_pdf_import")));
        let convert_index = args
            .iter()
            .position(|arg| arg == "--convert-to")
            .expect("--convert-to present");
        assert_eq!(args[convert_index + 1], "pdf");
    }

    // ---------- batch happy paths ----------

    #[test]
    fn office_document_converts_to_a_validated_pdf() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("Report.docx");
        write_file(&source, b"fake docx contents");
        let engine = FakeEngine::new(FakeMode::WritePdf);

        let (outcomes, _staging, started, finished) = run(
            &engine,
            DocOp::OfficeToPdf,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 1);
        assert_eq!(started.load(Ordering::Relaxed), 1);
        assert_eq!(finished.load(Ordering::Relaxed), 1);
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            DocOutcome::Completed { path, outputs } => {
                assert_eq!(path, &source);
                assert_eq!(outputs.len(), 1);
                let output = &outputs[0];
                assert!(output.output_path.ends_with("Report.pdf"));
                assert_eq!(output.page_count, 2);
                assert!(output.label.contains("2 pages"));
                let doc = load_document(&output.output_path).expect("valid pdf");
                assert_eq!(doc.get_pages().len(), 2);
            }
            other => panic!("expected completion, got {other:?}"),
        }
    }

    #[test]
    fn text_pdf_converts_to_a_pk_docx() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("letter.pdf");
        fixture_pdf(&source, &["hello"]);
        let engine = FakeEngine::new(FakeMode::WriteDocx);

        let (outcomes, _staging, _, _) = run(
            &engine,
            DocOp::PdfToWord,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 1);
        match &outcomes[0] {
            DocOutcome::Completed { outputs, .. } => {
                let output = &outputs[0];
                assert!(output.output_path.ends_with("letter.docx"));
                assert_eq!(output.page_count, 0);
                let bytes = std::fs::read(&output.output_path).expect("docx exists");
                assert_eq!(&bytes[..2], b"PK");
            }
            other => panic!("expected completion, got {other:?}"),
        }
    }

    // ---------- honest refusals and failures ----------

    #[test]
    fn scanned_pdf_is_refused_before_the_engine_runs() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("scan.pdf");
        fixture_pdf(&source, &["", ""]);
        let engine = FakeEngine::new(FakeMode::WriteDocx);

        let (outcomes, _staging, _, _) = run(
            &engine,
            DocOp::PdfToWord,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            DocOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::InvalidInput);
                assert!(error.message.contains("scanned or image-only"));
                assert!(error.message.contains("OCR"));
            }
            other => panic!("expected refusal, got {other:?}"),
        }
    }

    #[test]
    fn unsupported_extension_fails_without_invoking_the_engine() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("archive.zip");
        write_file(&source, b"not a document");
        let engine = FakeEngine::new(FakeMode::WritePdf);

        let (outcomes, _staging, _, _) = run(
            &engine,
            DocOp::OfficeToPdf,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            DocOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::InvalidInput);
                assert!(error.message.contains("supported formats"));
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn missing_output_is_reported_instead_of_a_fake_success() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("Report.docx");
        write_file(&source, b"fake docx contents");
        let engine = FakeEngine::new(FakeMode::WriteNothing);

        let (outcomes, _staging, _, _) = run(
            &engine,
            DocOp::OfficeToPdf,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        match &outcomes[0] {
            DocOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::Io);
                assert!(error.message.contains("produced no PDF"));
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn engine_failure_keeps_the_per_file_reason() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("Report.docx");
        write_file(&source, b"fake docx contents");
        let engine = FakeEngine::new(FakeMode::Fail);

        let (outcomes, _staging, _, _) = run(
            &engine,
            DocOp::OfficeToPdf,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        match &outcomes[0] {
            DocOutcome::Failed { error, .. } => {
                assert!(error.message.contains("failed on purpose"));
            }
            other => panic!("expected failure, got {other:?}"),
        }
    }

    // ---------- cancellation ----------

    #[test]
    fn pre_canceled_batch_reports_canceled_without_engine_calls() {
        let source_dir = tempfile::tempdir().expect("source");
        let first = source_dir.path().join("a.docx");
        let second = source_dir.path().join("b.docx");
        write_file(&first, b"a");
        write_file(&second, b"b");
        let engine = FakeEngine::new(FakeMode::WritePdf);
        let cancel = Arc::new(AtomicBool::new(true));

        let (outcomes, _staging, started, finished) =
            run(&engine, DocOp::OfficeToPdf, &[first, second], cancel);

        assert_eq!(engine.calls(), 0);
        assert_eq!(started.load(Ordering::Relaxed), 0);
        assert_eq!(finished.load(Ordering::Relaxed), 2);
        assert!(
            outcomes
                .iter()
                .all(|outcome| matches!(outcome, DocOutcome::Canceled { .. }))
        );
    }

    // ---------- wire contract ----------

    #[test]
    fn completed_outcome_serializes_exactly_like_the_pdf_contract() {
        let outcome = DocOutcome::Completed {
            path: PathBuf::from("C:/docs/report.docx"),
            outputs: vec![DocOutputEntry {
                staged_file_id: "staged-doc-0".to_string(),
                output_path: PathBuf::from("C:/staging/report.pdf"),
                label: "PDF · 2 pages".to_string(),
                page_count: 2,
            }],
        };
        let value = serde_json::to_value(&outcome).expect("serialize");
        assert_eq!(
            value,
            json!({
                "kind": "completed",
                "path": "C:/docs/report.docx",
                "outputs": [{
                    "stagedFileId": "staged-doc-0",
                    "outputPath": "C:/staging/report.pdf",
                    "label": "PDF · 2 pages",
                    "pageCount": 2,
                }],
            })
        );
    }

    #[test]
    fn engine_info_unavailable_carries_an_honest_message() {
        let info = DocEngineInfo::from(AppError::new(
            AppErrorCode::NotFound,
            "LibreOffice was not found.",
        ));
        assert!(!info.available);
        assert_eq!(info.message.as_deref(), Some("LibreOffice was not found."));
        assert!(info.path.is_none());
    }
}
