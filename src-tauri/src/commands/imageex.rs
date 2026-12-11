//! Tauri command shells for the advanced image tools (M9).
//!
//! Same shape as `commands/image.rs`: job-id bookkeeping, staging registration,
//! and progress events live here — all image logic stays pure in
//! `processing/imageops.rs`. Outputs reuse the shared `StagingManager`, so the
//! existing `save_converted` / `save_all_converted` / `discard_staged` flow
//! persists them with no new save commands or filesystem capability.

use crate::commands::image::{
    IMAGE_PROGRESS_EVENT, ImageProgressPayload, ImageProgressPhase, StagingState, job_cancels,
};
use crate::error::AppError;
use crate::paths::validate_read_path;
use crate::processing::imageops::{
    CropSpec, ImageExRequest, MetadataReport, batch, crop_preview, inspect_metadata,
};
use crate::processing::imaging::{ImageHooks, ImageOutcome};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::PoisonError;
use tauri::Emitter;

/// Runs one advanced-image batch (compress, crop, watermark, metadata strip,
/// favicon, Base64 encode/decode) and returns per-file outcomes in input
/// order. Completed files are registered in the shared staging area.
#[tauri::command]
pub fn imageex_batch_files(
    app: tauri::AppHandle,
    job_id: String,
    paths: Vec<String>,
    state: tauri::State<'_, StagingState>,
    request: ImageExRequest,
) -> Vec<ImageOutcome> {
    if let Err(error) = request.validate() {
        return paths
            .into_iter()
            .map(|path| ImageOutcome::Failed {
                path: PathBuf::from(path),
                error: error.clone(),
            })
            .collect();
    }

    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
        registry.insert(job_id.clone(), Arc::clone(&cancel));
    }

    // Keep a placeholder directory even when every path fails validation, so
    // the staging manager's batch counter stays honest and registration can
    // never point at a directory that does not exist.
    let staging_dir = match state.new_batch() {
        Ok(dir) => dir,
        Err(error) => {
            let mut registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
            registry.remove(&job_id);
            return vec![ImageOutcome::Failed {
                path: PathBuf::new(),
                error,
            }];
        }
    };

    let total = paths.len();
    let mut valid_indices = Vec::new();
    let mut valid_paths = Vec::new();
    let mut failures: Vec<(usize, ImageOutcome)> = Vec::new();
    for (index, path_str) in paths.into_iter().enumerate() {
        let path = PathBuf::from(path_str);
        match validate_read_path(&path) {
            Ok(()) => {
                valid_indices.push(index);
                valid_paths.push(path);
            }
            Err(error) => failures.push((index, ImageOutcome::Failed { path, error })),
        }
    }

    let emitter_for_started = Arc::new(app.clone());
    let emitter_for_finished = Arc::new(app);
    let event_id_for_started = job_id.clone();
    let event_id_for_finished = job_id.clone();
    let hooks = Arc::new(ImageHooks {
        on_started: Arc::new(move |_index, path| {
            let _ = emitter_for_started.emit(
                IMAGE_PROGRESS_EVENT,
                ImageProgressPayload {
                    job_id: event_id_for_started.clone(),
                    path: path.to_path_buf(),
                    phase: ImageProgressPhase::Started,
                    input_size_bytes: None,
                    output_size_bytes: None,
                    format: None,
                    width: None,
                    height: None,
                    code: None,
                    message: None,
                },
            );
        }),
        on_finished: Arc::new(move |_index, path, outcome| {
            let (phase, input_size_bytes, output_size_bytes, format, width, height, code, message) =
                match outcome {
                    ImageOutcome::Completed {
                        input_size_bytes,
                        output_size_bytes,
                        format,
                        width,
                        height,
                        ..
                    } => (
                        ImageProgressPhase::Completed,
                        Some(*input_size_bytes),
                        Some(*output_size_bytes),
                        Some(format.wire_name().to_string()),
                        Some(*width),
                        Some(*height),
                        None,
                        None,
                    ),
                    ImageOutcome::Failed { error, .. } => (
                        ImageProgressPhase::Error,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(error.code),
                        Some(error.message.clone()),
                    ),
                    ImageOutcome::Canceled { .. } => (
                        ImageProgressPhase::Canceled,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                    ),
                };
            let _ = emitter_for_finished.emit(
                IMAGE_PROGRESS_EVENT,
                ImageProgressPayload {
                    job_id: event_id_for_finished.clone(),
                    path: path.to_path_buf(),
                    phase,
                    input_size_bytes,
                    output_size_bytes,
                    format,
                    width,
                    height,
                    code,
                    message,
                },
            );
        }),
    });

    let batch_outcomes = batch(
        &valid_paths,
        &staging_dir,
        &request,
        4, // MAX_CONCURRENCY — same bounded pool as the hasher
        cancel,
        hooks,
    );

    let mut all_outcomes: Vec<Option<ImageOutcome>> = vec![None; total];
    for (batch_index, outcome) in batch_outcomes.into_iter().enumerate() {
        let original_index = valid_indices[batch_index];
        let outcome = match &outcome {
            ImageOutcome::Completed {
                staged_file_id,
                output_path,
                ..
            } => {
                let file_name = output_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("image");
                match state.register(staged_file_id, &staging_dir, file_name) {
                    Ok(()) => outcome,
                    Err(error) => ImageOutcome::Failed {
                        path: output_path.clone(),
                        error,
                    },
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
        let mut registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
        registry.remove(&job_id);
    }

    all_outcomes.into_iter().flatten().collect()
}

/// Reads metadata for each selected image. Failures are per-image reports so
/// one corrupt file never hides the others.
#[tauri::command]
pub fn image_metadata(paths: Vec<String>) -> Vec<MetadataReport> {
    inspect_metadata(&paths)
}

/// Renders a small PNG data-URL preview of a crop rectangle. Used by the Crop
/// tool before the user commits the batch.
#[tauri::command]
pub fn imageex_crop_preview(path: String, crop: CropSpec) -> Result<String, AppError> {
    crop_preview(&PathBuf::from(path), &crop)
}
