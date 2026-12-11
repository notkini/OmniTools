//! Tauri command shells for the M11 video tools.
//!
//! Thin IPC wrappers over `processing/video.rs`: job-id bookkeeping, staging
//! registration, and progress events live here. FFmpeg/ffprobe discovery is
//! reported as data, so a missing engine is an honest banner — never a crash
//! and never a fake result. File outputs stage through the shared
//! `StagingManager`, so the existing single/batch save flow persists them.
//!
//! Frame extraction produces a directory of images; `video_save_frames` copies
//! that directory into a new, uniquely named subfolder of a user-chosen
//! destination, because the shared save commands operate on single files.
//!
//! Inputs are always validated with `validate_read_path`; FFmpeg only ever
//! reads them. All writes land inside the Rust-owned staging directory.

use crate::commands::image::{StagingState, job_cancels};
use crate::error::{AppError, AppErrorCode};
use crate::paths::{validate_read_path, validate_write_path};
use crate::processing::ffmpeg::FfmpegEngineInfo;
use crate::processing::video::{
    FfmpegEngine, VideoHooks, VideoMetadataReport, VideoOutcome, VideoRequest, inspect_metadata,
    video_batch,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::Emitter;

/// Progress event name — the canonical channel the video queue store
/// subscribes to before invoking a batch.
pub const VIDEO_PROGRESS_EVENT: &str = "omnitools://video-progress";

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoProgressPhase {
    Started,
    Completed,
    Error,
    Canceled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoProgressPayload {
    pub job_id: String,
    pub path: PathBuf,
    pub phase: VideoProgressPhase,
    pub input_size_bytes: Option<u64>,
    pub output_size_bytes: Option<u64>,
    pub output_path: Option<PathBuf>,
    pub format: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// `None` when ffprobe cannot determine it (serialized as `null`).
    pub duration_seconds: Option<f64>,
    pub frame_count: Option<u32>,
    pub code: Option<AppErrorCode>,
    pub message: Option<String>,
}

/// Reports whether a local FFmpeg + ffprobe installation can be used. A
/// missing engine is information, not an error: the UI renders the message.
#[tauri::command]
pub fn video_engine_info() -> FfmpegEngineInfo {
    match FfmpegEngine::discover() {
        Ok(engine) => engine.info(),
        Err(error) => FfmpegEngineInfo::from(error),
    }
}

/// Runs one video batch (convert, compress, trim, GIF, frames) and returns
/// per-file outcomes in input order. Completed files are registered in the
/// shared staging area so the save flow can resolve them.
#[tauri::command]
pub fn video_batch_files(
    app: tauri::AppHandle,
    job_id: String,
    paths: Vec<String>,
    state: tauri::State<'_, StagingState>,
    request: VideoRequest,
) -> Vec<VideoOutcome> {
    if let Err(error) = request.validate() {
        return paths
            .into_iter()
            .map(|path| VideoOutcome::Failed {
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
                .map(|path| VideoOutcome::Failed {
                    path: PathBuf::from(path),
                    error: error.clone(),
                })
                .collect();
        }
    };

    let total = paths.len();
    let mut valid_indices = Vec::new();
    let mut valid_paths: Vec<PathBuf> = Vec::new();
    let mut failures: Vec<(usize, VideoOutcome)> = Vec::new();
    for (index, path_str) in paths.into_iter().enumerate() {
        let path = PathBuf::from(path_str);
        match validate_read_path(&path) {
            Ok(()) => {
                valid_indices.push(index);
                valid_paths.push(path);
            }
            Err(error) => failures.push((index, VideoOutcome::Failed { path, error })),
        }
    }

    let batch_outcomes = match FfmpegEngine::discover() {
        Ok(engine) => {
            let started_app = Arc::new(app.clone());
            let finished_app = Arc::new(app);
            let started_job = job_id.clone();
            let finished_job = job_id.clone();
            let hooks = Arc::new(VideoHooks {
                on_started: Arc::new(move |_index, path| {
                    let _ = started_app.emit(
                        VIDEO_PROGRESS_EVENT,
                        VideoProgressPayload {
                            job_id: started_job.clone(),
                            path: path.to_path_buf(),
                            phase: VideoProgressPhase::Started,
                            input_size_bytes: None,
                            output_size_bytes: None,
                            output_path: None,
                            format: None,
                            width: None,
                            height: None,
                            duration_seconds: None,
                            frame_count: None,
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
                        width,
                        height,
                        duration_seconds,
                        frame_count,
                        code,
                        message,
                    ) = match outcome {
                        VideoOutcome::Completed {
                            input_size_bytes,
                            output_size_bytes,
                            output_path,
                            format,
                            width,
                            height,
                            duration_seconds,
                            frame_count,
                            ..
                        } => (
                            VideoProgressPhase::Completed,
                            Some(*input_size_bytes),
                            Some(*output_size_bytes),
                            Some(output_path.clone()),
                            Some(format.clone()),
                            *width,
                            *height,
                            *duration_seconds,
                            *frame_count,
                            None,
                            None,
                        ),
                        VideoOutcome::Failed { error, .. } => (
                            VideoProgressPhase::Error,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(error.code),
                            Some(error.message.clone()),
                        ),
                        VideoOutcome::Canceled { .. } => (
                            VideoProgressPhase::Canceled,
                            None,
                            None,
                            None,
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
                        VIDEO_PROGRESS_EVENT,
                        VideoProgressPayload {
                            job_id: finished_job.clone(),
                            path: path.to_path_buf(),
                            phase,
                            input_size_bytes,
                            output_size_bytes,
                            output_path,
                            format,
                            width,
                            height,
                            duration_seconds,
                            frame_count,
                            code,
                            message,
                        },
                    );
                }),
            });
            video_batch(&valid_paths, &staging_dir, &request, &engine, cancel, hooks)
        }
        Err(error) => valid_paths
            .iter()
            .map(|path| VideoOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect(),
    };

    // Register completed outputs so save commands can resolve
    // staged_file_id → (batch dir, real file or folder name). A registration
    // failure becomes an honest per-file error keyed by the input path.
    let mut all_outcomes: Vec<Option<VideoOutcome>> = vec![None; total];
    for (batch_index, outcome) in batch_outcomes.into_iter().enumerate() {
        let original_index = valid_indices[batch_index];
        let outcome = match &outcome {
            VideoOutcome::Completed {
                path,
                output_path,
                staged_file_id,
                ..
            } => {
                let file_name = output_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("video");
                match state.register(staged_file_id, &staging_dir, file_name) {
                    Ok(()) => outcome,
                    Err(error) => VideoOutcome::Failed {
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

/// Reads container/stream metadata for each selected file. Failures are
/// per-file reports so one corrupt file never hides the others.
#[tauri::command]
pub fn video_metadata(paths: Vec<String>) -> Vec<VideoMetadataReport> {
    let engine = match FfmpegEngine::discover() {
        Ok(engine) => engine,
        Err(error) => {
            return paths
                .into_iter()
                .map(|path| VideoMetadataReport::failed(&PathBuf::from(path), error.clone()))
                .collect();
        }
    };
    inspect_metadata(&paths, &engine)
}

/// Cancels a running video batch. Pending files become canceled; the
/// in-flight FFmpeg process is killed at the next poll.
#[tauri::command]
pub fn video_cancel(job_id: String) -> bool {
    let registry = job_cancels().lock().unwrap_or_else(PoisonError::into_inner);
    match registry.get(&job_id) {
        Some(cancel) => {
            cancel.store(true, Ordering::Relaxed);
            true
        }
        None => false,
    }
}

/// Saves a staged frame bundle (a directory of images) into a new subfolder of
/// the chosen destination. Collisions get `_1`, `_2`, … suffixes; a partially
/// copied folder is removed rather than left behind half-written.
/// Returns the created folder path.
#[tauri::command]
pub fn video_save_frames(
    state: tauri::State<'_, StagingState>,
    staged_file_id: String,
    destination: String,
) -> Result<String, AppError> {
    let staged = state.resolve_staged(&staged_file_id)?;
    if !staged.path.is_dir() {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            "this staged output is not a frame folder — use the regular save action",
        ));
    }

    let created = save_frame_bundle(&staged.path, &staged.file_name, &PathBuf::from(destination))?;
    Ok(created.to_string_lossy().into_owned())
}

/// Copies a staged frame folder into a new, uniquely named subfolder of
/// `destination`. Kept separate from the Tauri command so the naming and
/// copy rules are unit-testable without launching the app.
fn save_frame_bundle(
    source: &Path,
    file_name: &str,
    destination: &Path,
) -> Result<PathBuf, AppError> {
    validate_write_path(destination)?;
    if !destination.is_dir() {
        return Err(AppError::new(
            AppErrorCode::NotFound,
            format!("destination is not a directory: {}", destination.display()),
        ));
    }

    let target = unique_frame_target(destination, file_name)?;
    validate_write_path(&target)?;
    std::fs::create_dir(&target).map_err(|error| AppError::from_io_with_path(&error, &target))?;

    match copy_frame_bundle(source, &target) {
        Ok(0) => {
            let _ = std::fs::remove_dir_all(&target);
            Err(AppError::new(
                AppErrorCode::NotFound,
                "the staged frame folder is empty — process the video again",
            ))
        }
        Ok(_) => Ok(target),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&target);
            Err(error)
        }
    }
}

/// First free folder name in `destination`, appending `_1`, `_2`, … on
/// collisions. The 9,999 cap turns a pathological destination into an honest
/// error instead of an unbounded loop.
fn unique_frame_target(destination: &Path, file_name: &str) -> Result<PathBuf, AppError> {
    let mut target = destination.join(file_name);
    let mut counter = 1u32;
    while target.exists() {
        if counter > 9999 {
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "could not find a free folder name for {file_name} in {}",
                    destination.display()
                ),
            ));
        }
        target = destination.join(format!("{file_name}_{counter}"));
        counter += 1;
    }
    Ok(target)
}

fn copy_frame_bundle(source: &Path, target: &Path) -> Result<u32, AppError> {
    let entries = std::fs::read_dir(source).map_err(|e| AppError::from_io_with_path(&e, source))?;
    let mut copied = 0u32;
    for entry in entries {
        let entry = entry.map_err(|e| AppError::from_io_with_path(&e, source))?;
        let path = entry.path();
        let metadata =
            std::fs::metadata(&path).map_err(|e| AppError::from_io_with_path(&e, &path))?;
        if !metadata.is_file() {
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "unexpected non-file entry in the staged frame folder: {}",
                    path.display()
                ),
            ));
        }
        let file_name = entry.file_name();
        let destination = target.join(&file_name);
        std::fs::copy(&path, &destination)
            .map_err(|e| AppError::from_io_with_path(&e, &destination))?;
        copied += 1;
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write_frame(dir: &Path, name: &str, contents: &[u8]) {
        fs::write(dir.join(name), contents).expect("write frame");
    }

    fn staged_bundle(root: &Path) -> PathBuf {
        let source = root.join("staged_frames");
        fs::create_dir(&source).expect("create staged bundle");
        write_frame(&source, "clip_frame_00001.png", b"frame-one");
        write_frame(&source, "clip_frame_00002.png", b"frame-two");
        source
    }

    #[test]
    fn copy_frame_bundle_copies_every_file_byte_for_byte() {
        let root = tempfile::tempdir().expect("tempdir");
        let source = staged_bundle(root.path());
        let target = root.path().join("copied");
        fs::create_dir(&target).expect("create target");

        let copied = copy_frame_bundle(&source, &target).expect("copy");

        assert_eq!(copied, 2);
        assert_eq!(
            fs::read(target.join("clip_frame_00001.png")).expect("read"),
            b"frame-one"
        );
        assert_eq!(
            fs::read(target.join("clip_frame_00002.png")).expect("read"),
            b"frame-two"
        );
    }

    #[test]
    fn save_frame_bundle_picks_a_unique_folder_and_leaves_existing_ones_alone() {
        let root = tempfile::tempdir().expect("tempdir");
        let source = staged_bundle(root.path());
        let destination = root.path().join("out");
        fs::create_dir(&destination).expect("create destination");

        let existing = destination.join("clip_frames");
        fs::create_dir(&existing).expect("create existing");
        fs::write(existing.join("keep.txt"), b"keep").expect("seed existing");
        fs::create_dir(destination.join("clip_frames_1")).expect("create second existing");

        let created = save_frame_bundle(&source, "clip_frames", &destination).expect("save bundle");

        assert_eq!(
            created.file_name().and_then(|name| name.to_str()),
            Some("clip_frames_2")
        );
        assert_eq!(
            fs::read(created.join("clip_frame_00001.png")).expect("read"),
            b"frame-one"
        );
        // The pre-existing folder is never overwritten or merged into.
        assert_eq!(
            fs::read(existing.join("keep.txt")).expect("read keep"),
            b"keep"
        );
        assert!(!existing.join("clip_frame_00001.png").exists());
    }

    #[test]
    fn empty_frame_bundle_is_refused_and_its_target_folder_is_removed() {
        let root = tempfile::tempdir().expect("tempdir");
        let source = root.path().join("empty_frames");
        fs::create_dir(&source).expect("create empty source");
        let destination = root.path().join("out");
        fs::create_dir(&destination).expect("create destination");

        let error = save_frame_bundle(&source, "empty_frames", &destination)
            .expect_err("empty bundle must fail");

        assert_eq!(error.code, AppErrorCode::NotFound);
        assert!(error.message.contains("empty"));
        assert!(
            !destination.join("empty_frames").exists(),
            "a failed save must not leave an empty folder behind"
        );
    }

    #[test]
    fn nested_entries_abort_the_copy_and_clean_up_the_target() {
        let root = tempfile::tempdir().expect("tempdir");
        let source = root.path().join("nested_frames");
        fs::create_dir(&source).expect("create source");
        write_frame(&source, "clip_frame_00001.png", b"frame-one");
        fs::create_dir(source.join("unexpected_dir")).expect("create nested dir");
        let destination = root.path().join("out");
        fs::create_dir(&destination).expect("create destination");

        let error = save_frame_bundle(&source, "nested_frames", &destination)
            .expect_err("nested entry must fail");

        assert_eq!(error.code, AppErrorCode::Io);
        assert!(error.message.contains("non-file entry"));
        assert!(
            !destination.join("nested_frames").exists(),
            "a failed save must remove the partially written folder"
        );
    }

    #[test]
    fn a_missing_destination_is_rejected_without_writing_anything() {
        let root = tempfile::tempdir().expect("tempdir");
        let source = staged_bundle(root.path());
        let destination = root.path().join("does-not-exist");

        let error = save_frame_bundle(&source, "clip_frames", &destination)
            .expect_err("missing destination must fail");

        assert_eq!(error.code, AppErrorCode::NotFound);
        assert!(!destination.exists());
    }
}
