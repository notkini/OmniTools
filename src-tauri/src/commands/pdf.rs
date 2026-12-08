//! Tauri command shells — thin IPC wrappers over `processing/pdfops`. The
//! only logic here is job-id bookkeeping, staging registration, and event
//! emission — no business logic (same shape as `commands/image.rs`).
//!
//! Outputs stage through the shared `StagingManager`, so the existing
//! `save_converted` / `save_all_converted` / `discard_staged` flow persists
//! them — no new save commands, no new capability, no extra FS surface.

use crate::commands::image::{StagingState, job_cancels};
use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use crate::processing::pdfops::{
    MAX_CONCURRENCY, MergeOutcome, OutputEntry, PdfHooks, PdfMetadataView, PdfOp, PdfOutcome,
    load_document, merge_pdfs, pdf_batch, read_metadata,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;

/// Progress event name — the canonical channel the queue store subscribes to.
pub const PDF_PROGRESS_EVENT: &str = "omnitools://pdf-progress";

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfProgressPhase {
    Started,
    Completed,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfProgressPayload {
    pub job_id: String,
    pub path: PathBuf,
    pub phase: PdfProgressPhase,
    /// Number of staged outputs the file produced (known when completed).
    pub output_count: u8,
    pub code: Option<AppErrorCode>,
    pub message: Option<String>,
}

/// Page-count readout for file lists shown before running anything.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfInfo {
    pub page_count: u32,
}

/// Reads the page count of a PDF without modifying anything. Inputs that
/// cannot be read (encrypted, corrupt, missing) fail with a real reason —
/// the frontend shows "unknown" only when this command actually failed.
#[tauri::command]
pub fn pdf_info(path: String) -> Result<PdfInfo, AppError> {
    let path = PathBuf::from(path);
    validate_read_path(&path)?;
    let document = load_document(&path)?;
    Ok(PdfInfo {
        page_count: document.get_pages().len() as u32,
    })
}

/// Batch page operations (split / extract / rotate / reorder). Mirrors
/// `convert_files`: registers a cancel flag, stages outputs into this
/// batch's staging directory, emits started + terminal events per file, and
/// registers every staged output with the shared staging manager.
#[tauri::command]
pub fn pdf_batch_files(
    app: tauri::AppHandle,
    job_id: String,
    paths: Vec<String>,
    state: tauri::State<'_, StagingState>,
    op: PdfOp,
) -> Vec<PdfOutcome> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut registry = job_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.insert(job_id.clone(), Arc::clone(&cancel));
    }

    let staging_dir = match state.new_batch() {
        Ok(dir) => dir,
        // Staging setup failed — nothing can run. One aggregated failure for
        // the job, the same way converter batches report it.
        Err(error) => {
            return vec![PdfOutcome::Failed {
                path: PathBuf::new(),
                error,
            }];
        }
    };

    // Validate each input path. Paths failing validation become per-file
    // failures without aborting the batch.
    let total = paths.len();
    let mut valid_indices = Vec::new();
    let mut valid_paths: Vec<PathBuf> = Vec::new();
    let mut failures: Vec<(usize, PdfOutcome)> = Vec::new();
    for (index, path_str) in paths.into_iter().enumerate() {
        let path = PathBuf::from(path_str);
        match validate_read_path(&path) {
            Ok(()) => {
                valid_indices.push(index);
                valid_paths.push(path);
            }
            Err(error) => {
                failures.push((index, PdfOutcome::Failed { path, error }));
            }
        }
    }

    let hooks = Arc::new(PdfHooks {
        on_started: {
            let app = app.clone();
            let job_id = job_id.clone();
            Arc::new(move |_index: usize, path: &std::path::Path| {
                let _ = app.emit(
                    PDF_PROGRESS_EVENT,
                    PdfProgressPayload {
                        job_id: job_id.clone(),
                        path: path.to_path_buf(),
                        phase: PdfProgressPhase::Started,
                        output_count: 0,
                        code: None,
                        message: None,
                    },
                );
            })
        },
        on_finished: {
            let app = app.clone();
            let job_id = job_id.clone();
            Arc::new(
                move |_index: usize, path: &std::path::Path, outcome: &PdfOutcome| {
                    let (phase, output_count, code, message) = match outcome {
                        PdfOutcome::Completed { outputs, .. } => (
                            PdfProgressPhase::Completed,
                            u8::try_from(outputs.len()).unwrap_or(u8::MAX),
                            None,
                            None,
                        ),
                        PdfOutcome::Failed { error, .. } => (
                            PdfProgressPhase::Error,
                            0,
                            Some(error.code),
                            Some(error.message.clone()),
                        ),
                        PdfOutcome::Canceled { .. } => (PdfProgressPhase::Canceled, 0, None, None),
                    };
                    let _ = app.emit(
                        PDF_PROGRESS_EVENT,
                        PdfProgressPayload {
                            job_id: job_id.clone(),
                            path: path.to_path_buf(),
                            phase,
                            output_count,
                            code,
                            message,
                        },
                    );
                },
            )
        },
    });

    let batch_outcomes = pdf_batch(
        &valid_paths,
        &staging_dir,
        &op,
        MAX_CONCURRENCY,
        cancel,
        hooks,
    );

    // Register completed outputs with the staging manager so the save
    // commands can resolve staged_file_id → (batch dir, real file name).
    let mut all_outcomes: Vec<Option<PdfOutcome>> = vec![None; total];
    for (batch_index, outcome) in batch_outcomes.into_iter().enumerate() {
        let original_index = valid_indices[batch_index];
        let outcome = match &outcome {
            PdfOutcome::Completed { outputs, .. } => {
                if register_outputs(outputs, &state, &staging_dir) {
                    outcome
                } else {
                    PdfOutcome::Failed {
                        path: outcome_path(&outcome),
                        error: AppError::new(
                            AppErrorCode::Io,
                            "staging registration failed for this output",
                        ),
                    }
                }
            }
            _ => outcome,
        };
        all_outcomes[original_index] = Some(outcome);
    }
    for (original_index, outcome) in failures {
        all_outcomes[original_index] = Some(outcome);
    }

    {
        let mut registry = job_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.remove(&job_id);
    }

    all_outcomes.into_iter().flatten().collect()
}

fn outcome_path(outcome: &PdfOutcome) -> PathBuf {
    match outcome {
        PdfOutcome::Completed { path, .. } => path.clone(),
        PdfOutcome::Failed { path, .. } => path.clone(),
        PdfOutcome::Canceled { path } => path.clone(),
    }
}

/// Registers every staged output of one completed row. Returns false only
/// on registration failure, which then surfaces as an honest row error.
fn register_outputs(
    outputs: &[OutputEntry],
    state: &StagingState,
    batch_dir: &std::path::Path,
) -> bool {
    for output in outputs {
        let Some(file_name) = output
            .output_path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string)
        else {
            return false;
        };
        if state
            .register(&output.staged_file_id, batch_dir, &file_name)
            .is_err()
        {
            return false;
        }
    }
    true
}

/// Cancels a running PDF batch. Pending files become canceled; in-flight
/// files stop at the next checkpoint. Returns false if the job already
/// finished.
#[tauri::command]
pub fn pdf_cancel(job_id: String) -> bool {
    let registry = job_cancels()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match registry.get(&job_id) {
        Some(cancel) => {
            cancel.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// Merge failure with honest per-file reasons (the frontend renders the list).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeFailure {
    pub error: AppError,
    pub failures: Vec<crate::processing::pdfops::SkippedFile>,
}

/// Merges PDFs in the given order into one staged document. When
/// `skipInvalidSoftly` is true, unreadable files are skipped and reported in
/// `skipped`; otherwise any unreadable file fails the merge up front with
/// per-file reasons (the frontend checkbox makes this choice explicit).
#[tauri::command]
pub fn pdf_merge(
    paths: Vec<String>,
    skip_invalid_softly: bool,
    state: tauri::State<'_, StagingState>,
) -> Result<crate::processing::pdfops::MergeOutcome, MergeFailure> {
    let staging_dir = state.new_batch().map_err(|error| MergeFailure {
        error,
        failures: Vec::new(),
    })?;
    let output_path = staging_dir.join("merged.pdf");

    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let outcome = merge_pdfs(
        &paths,
        &output_path,
        skip_invalid_softly,
        &AtomicBool::new(false),
    );

    match outcome {
        MergeOutcome::Completed {
            output_path,
            staged_file_id,
            page_count,
            skipped,
        } => {
            if let Some(file_name) = output_path
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_string)
            {
                let _ = state.register(&staged_file_id, &staging_dir, &file_name);
            }
            Ok(MergeOutcome::Completed {
                output_path,
                staged_file_id,
                page_count,
                skipped,
            })
        }
        MergeOutcome::Failed { error, failures } => Err(MergeFailure { error, failures }),
    }
}

/// Read-only metadata snapshot for the inspector (M7). Thin shell over
/// `processing::pdfops::read_metadata` — encrypted documents come back with
/// a populated `encrypted` flag rather than an error, and the inspector
/// renders that state honestly.
#[tauri::command]
pub fn pdf_read_metadata(path: String) -> Result<PdfMetadataView, AppError> {
    let path = PathBuf::from(&path);
    validate_read_path(&path)?;
    read_metadata(&path)
}
