//! Tauri command shells for the M10 audio tools.
//!
//! Thin IPC wrappers over `processing/audio.rs`: job-id bookkeeping, staging
//! registration, and progress events live here. FFmpeg/ffprobe discovery is
//! reported as data, so a missing engine is an honest banner — never a crash
//! and never a fake result. Outputs stage through the shared `StagingManager`,
//! so the existing `save_converted` / `save_all_converted` / `discard_staged`
//! flow persists them with no new save commands or filesystem capability.
//!
//! Inputs are always validated with `validate_read_path`; FFmpeg only ever
//! reads them. All writes land inside the Rust-owned staging directory.

use crate::commands::image::{StagingState, job_cancels};
use crate::error::AppErrorCode;
use crate::paths::validate_read_path;
use crate::processing::audio::{
    AudioEngine, AudioEngineInfo, AudioHooks, AudioMetadataReport, AudioOutcome, AudioRequest,
    audio_batch, inspect_metadata,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;

/// Progress event name — the canonical channel the audio queue store
/// subscribes to before invoking a batch.
pub const AUDIO_PROGRESS_EVENT: &str = "omnitools://audio-progress";

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioProgressPhase {
    Started,
    Completed,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioProgressPayload {
    pub job_id: String,
    pub path: PathBuf,
    pub phase: AudioProgressPhase,
    pub input_size_bytes: Option<u64>,
    pub output_size_bytes: Option<u64>,
    pub output_path: Option<PathBuf>,
    pub format: Option<String>,
    /// `None` when ffprobe cannot determine it (serialized as `null`).
    pub duration_seconds: Option<f64>,
    pub code: Option<AppErrorCode>,
    pub message: Option<String>,
}

/// Reports whether a local FFmpeg + ffprobe installation can be used. A
/// missing engine is information, not an error: the UI renders the message.
#[tauri::command]
pub fn audio_engine_info() -> AudioEngineInfo {
    match AudioEngine::discover() {
        Ok(engine) => engine.info(),
        Err(error) => AudioEngineInfo::from(error),
    }
}

/// Runs one audio batch (convert, compress, trim, tag write, extract) and
/// returns per-file outcomes in input order. Completed files are registered in
/// the shared staging area so the save flow can resolve them.
#[tauri::command]
pub fn audio_batch_files(
    app: tauri::AppHandle,
    job_id: String,
    paths: Vec<String>,
    state: tauri::State<'_, StagingState>,
    request: AudioRequest,
) -> Vec<AudioOutcome> {
    if let Err(error) = request.validate() {
        return paths
            .into_iter()
            .map(|path| AudioOutcome::Failed {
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

    let staging_dir = match state.new_batch() {
        Ok(dir) => dir,
        Err(error) => {
            let mut registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
            registry.remove(&job_id);
            return paths
                .into_iter()
                .map(|path| AudioOutcome::Failed {
                    path: PathBuf::from(path),
                    error: error.clone(),
                })
                .collect();
        }
    };

    let total = paths.len();
    let mut valid_indices = Vec::new();
    let mut valid_paths: Vec<PathBuf> = Vec::new();
    let mut failures: Vec<(usize, AudioOutcome)> = Vec::new();
    for (index, path_str) in paths.into_iter().enumerate() {
        let path = PathBuf::from(path_str);
        match validate_read_path(&path) {
            Ok(()) => {
                valid_indices.push(index);
                valid_paths.push(path);
            }
            Err(error) => failures.push((index, AudioOutcome::Failed { path, error })),
        }
    }

    let batch_outcomes = match AudioEngine::discover() {
        Ok(engine) => {
            let started_app = Arc::new(app.clone());
            let finished_app = Arc::new(app);
            let started_job = job_id.clone();
            let finished_job = job_id.clone();
            let hooks = Arc::new(AudioHooks {
                on_started: Arc::new(move |_index, path| {
                    let _ = started_app.emit(
                        AUDIO_PROGRESS_EVENT,
                        AudioProgressPayload {
                            job_id: started_job.clone(),
                            path: path.to_path_buf(),
                            phase: AudioProgressPhase::Started,
                            input_size_bytes: None,
                            output_size_bytes: None,
                            output_path: None,
                            format: None,
                            duration_seconds: None,
                            code: None,
                            message: None,
                        },
                    );
                }),
                on_finished: Arc::new(move |_index, path, outcome| {
                    let (
                        phase,
                        input_size_bytes,
                        output_size_bytes,
                        output_path,
                        format,
                        duration_seconds,
                        code,
                        message,
                    ) = match outcome {
                        AudioOutcome::Completed {
                            input_size_bytes,
                            output_size_bytes,
                            output_path,
                            format,
                            duration_seconds,
                            ..
                        } => (
                            AudioProgressPhase::Completed,
                            Some(*input_size_bytes),
                            Some(*output_size_bytes),
                            Some(output_path.clone()),
                            Some(format.clone()),
                            *duration_seconds,
                            None,
                            None,
                        ),
                        AudioOutcome::Failed { error, .. } => (
                            AudioProgressPhase::Error,
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(error.code),
                            Some(error.message.clone()),
                        ),
                        AudioOutcome::Canceled { .. } => (
                            AudioProgressPhase::Canceled,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                        ),
                    };
                    let _ = finished_app.emit(
                        AUDIO_PROGRESS_EVENT,
                        AudioProgressPayload {
                            job_id: finished_job.clone(),
                            path: path.to_path_buf(),
                            phase,
                            input_size_bytes,
                            output_size_bytes,
                            output_path,
                            format,
                            duration_seconds,
                            code,
                            message,
                        },
                    );
                }),
            });
            audio_batch(&valid_paths, &staging_dir, &request, &engine, cancel, hooks)
        }
        Err(error) => valid_paths
            .iter()
            .map(|path| AudioOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect(),
    };

    // Register completed outputs so save commands can resolve
    // staged_file_id → (batch dir, real file name). A registration failure
    // becomes an honest per-file error keyed by the original input path.
    let mut all_outcomes: Vec<Option<AudioOutcome>> = vec![None; total];
    for (batch_index, outcome) in batch_outcomes.into_iter().enumerate() {
        let original_index = valid_indices[batch_index];
        let outcome = match &outcome {
            AudioOutcome::Completed {
                path,
                output_path,
                staged_file_id,
                ..
            } => {
                let file_name = output_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("audio");
                match state.register(staged_file_id, &staging_dir, file_name) {
                    Ok(()) => outcome,
                    Err(error) => AudioOutcome::Failed {
                        path: path.clone(),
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

/// Reads ID3/Vorbis metadata and technical facts for each selected file.
/// Failures are per-file reports so one corrupt file never hides the others.
#[tauri::command]
pub fn audio_metadata(paths: Vec<String>) -> Vec<AudioMetadataReport> {
    let engine = match AudioEngine::discover() {
        Ok(engine) => engine,
        Err(error) => {
            return paths
                .into_iter()
                .map(|path| AudioMetadataReport::failed(&PathBuf::from(path), error.clone()))
                .collect();
        }
    };
    inspect_metadata(&paths, &engine)
}

/// Cancels a running audio batch. Pending files become canceled; the
/// in-flight FFmpeg process is killed at the next poll.
#[tauri::command]
pub fn audio_cancel(job_id: String) -> bool {
    let registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
    match registry.get(&job_id) {
        Some(cancel) => {
            cancel.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}
