//! Tauri command shells — thin IPC wrappers over `processing/docconv`.
//!
//! Only job-id bookkeeping, staging registration, and event emission live
//! here (same shape as `commands/pdf.rs`). LibreOffice discovery is reported
//! as data, so a missing engine is an honest banner — never a crash.
//!
//! Outputs stage through the shared `StagingManager`, so the existing
//! `save_converted` / `save_all_converted` / `discard_staged` flow persists
//! them — no new save commands and no extra filesystem capability.

use crate::commands::image::{StagingState, job_cancels};
use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use crate::processing::docconv::{
    DocEngineInfo, DocHooks, DocOp, DocOutcome, DocOutputEntry, SofOfficeEngine, docs_batch,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;

/// Progress event name — the canonical channel the queue store subscribes to.
pub const DOCS_PROGRESS_EVENT: &str = "omnitools://docs-progress";

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DocsProgressPhase {
    Started,
    Completed,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocsProgressPayload {
    pub job_id: String,
    pub path: PathBuf,
    pub phase: DocsProgressPhase,
    /// Number of staged outputs the file produced (known when completed).
    pub output_count: u8,
    pub code: Option<AppErrorCode>,
    pub message: Option<String>,
}

/// Reports whether a local LibreOffice installation can be used. A missing
/// engine is information, not an error: the UI renders the message verbatim.
#[tauri::command]
pub fn docs_engine_info() -> DocEngineInfo {
    match SofOfficeEngine::discover() {
        Ok(engine) => engine.info(),
        Err(error) => DocEngineInfo::from(error),
    }
}

/// Batch office ↔ PDF conversion. Mirrors `pdf_batch_files`: registers a
/// cancel flag, stages outputs into this batch's staging directory, emits
/// started + terminal events per file, and registers every staged output with
/// the shared staging manager.
#[tauri::command]
pub fn docs_batch_files(
    app: tauri::AppHandle,
    job_id: String,
    paths: Vec<String>,
    state: tauri::State<'_, StagingState>,
    op: DocOp,
) -> Vec<DocOutcome> {
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut registry = job_cancels()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.insert(job_id.clone(), Arc::clone(&cancel));
    }

    let staging_dir = match state.new_batch() {
        Ok(dir) => dir,
        Err(error) => {
            let mut registry = job_cancels()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            registry.remove(&job_id);
            drop(registry);
            return vec![DocOutcome::Failed {
                path: PathBuf::new(),
                error,
            }];
        }
    };

    let total = paths.len();
    let mut valid_indices = Vec::new();
    let mut valid_paths: Vec<PathBuf> = Vec::new();
    let mut failures: Vec<(usize, DocOutcome)> = Vec::new();
    for (index, path_str) in paths.into_iter().enumerate() {
        let path = PathBuf::from(path_str);
        match validate_read_path(&path) {
            Ok(()) => {
                valid_indices.push(index);
                valid_paths.push(path);
            }
            Err(error) => {
                failures.push((index, DocOutcome::Failed { path, error }));
            }
        }
    }

    let engine = SofOfficeEngine::discover();
    let batch_outcomes = match &engine {
        Ok(engine) => {
            let hooks = Arc::new(DocHooks {
                on_started: {
                    let app = app.clone();
                    let job_id = job_id.clone();
                    Arc::new(move |_index: usize, path: &std::path::Path| {
                        let _ = app.emit(
                            DOCS_PROGRESS_EVENT,
                            DocsProgressPayload {
                                job_id: job_id.clone(),
                                path: path.to_path_buf(),
                                phase: DocsProgressPhase::Started,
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
                        move |_index: usize, path: &std::path::Path, outcome: &DocOutcome| {
                            let (phase, output_count, code, message) = match outcome {
                                DocOutcome::Completed { outputs, .. } => (
                                    DocsProgressPhase::Completed,
                                    u8::try_from(outputs.len()).unwrap_or(u8::MAX),
                                    None,
                                    None,
                                ),
                                DocOutcome::Failed { error, .. } => (
                                    DocsProgressPhase::Error,
                                    0,
                                    Some(error.code),
                                    Some(error.message.clone()),
                                ),
                                DocOutcome::Canceled { .. } => {
                                    (DocsProgressPhase::Canceled, 0, None, None)
                                }
                            };
                            let _ = app.emit(
                                DOCS_PROGRESS_EVENT,
                                DocsProgressPayload {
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
            docs_batch(
                &valid_paths,
                &staging_dir,
                op,
                engine,
                Arc::clone(&cancel),
                hooks,
            )
        }
        Err(error) => valid_paths
            .iter()
            .map(|path| DocOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect(),
    };

    // Register completed outputs with the staging manager so the save
    // commands can resolve staged_file_id → (batch dir, real file name).
    let mut all_outcomes: Vec<Option<DocOutcome>> = vec![None; total];
    for (batch_index, outcome) in batch_outcomes.into_iter().enumerate() {
        let original_index = valid_indices[batch_index];
        let outcome = match &outcome {
            DocOutcome::Completed { outputs, .. } => {
                if register_outputs(outputs, &state, &staging_dir) {
                    outcome
                } else {
                    DocOutcome::Failed {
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

fn outcome_path(outcome: &DocOutcome) -> PathBuf {
    match outcome {
        DocOutcome::Completed { path, .. } => path.clone(),
        DocOutcome::Failed { path, .. } => path.clone(),
        DocOutcome::Canceled { path } => path.clone(),
    }
}

/// Registers every staged output of one completed row. Returns false only on
/// registration failure, which then surfaces as an honest row error.
fn register_outputs(
    outputs: &[DocOutputEntry],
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

/// Cancels a running document batch. Pending files become canceled; the
/// in-flight LibreOffice process is killed at the next poll.
#[tauri::command]
pub fn docs_cancel(job_id: String) -> bool {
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
