//! Shared discovery and probing for a **system-installed FFmpeg** (M10/M11).
//!
//! FFmpeg is an external executable — LGPL/GPL builds are never bundled and
//! never a Cargo dependency. Detection happens at runtime: explicit
//! `OMNITOOLS_FFMPEG_PATH` override, then `PATH`, then standard install
//! locations. Every candidate (and its sibling `ffprobe`) is probed with
//! `-version`; merely existing on disk is not enough. A missing engine is an
//! honest availability value, never a fake result.
//!
//! Audio (`processing/audio.rs`) and video (`processing/video.rs`) share this
//! one engine so discovery, version probing, and ffprobe JSON reading cannot
//! drift apart.

use crate::error::{AppError, AppErrorCode};
use crate::processing::exec::{hidden_command, run_command, stderr_tail};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Version probes must be quick — a candidate that hangs is not usable.
const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// ffprobe is a local metadata read; it should finish in milliseconds.
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

const ERROR_MAX_LINES: usize = 4;
const ERROR_MAX_CHARS: usize = 600;

/// Video containers accepted by video processing and audio extraction.
/// Audio-only extensions are deliberately excluded.
pub const VIDEO_INPUT_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "webm", "flv", "wmv", "m4v", "ts", "mts", "m2ts", "3gp", "ogv",
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FfmpegEngineInfo {
    pub available: bool,
    pub ffmpeg_path: Option<PathBuf>,
    pub ffprobe_path: Option<PathBuf>,
    pub version: Option<String>,
    pub message: Option<String>,
}

impl FfmpegEngineInfo {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            available: false,
            ffmpeg_path: None,
            ffprobe_path: None,
            version: None,
            message: Some(message.into()),
        }
    }
}

impl From<AppError> for FfmpegEngineInfo {
    fn from(error: AppError) -> Self {
        Self::unavailable(error.message)
    }
}

/// A detected, version-probed FFmpeg + ffprobe pair.
#[derive(Debug, Clone)]
pub struct FfmpegEngine {
    ffmpeg: PathBuf,
    ffprobe: PathBuf,
    version: String,
}

impl FfmpegEngine {
    /// Finds a usable FFmpeg installation.
    ///
    /// Search order: explicit `OMNITOOLS_FFMPEG_PATH` (authoritative when
    /// set), then `PATH`, then standard install locations. Every candidate is
    /// probed, and its sibling `ffprobe` (or one found on `PATH`) must also
    /// answer `-version`.
    pub fn discover() -> Result<Self, AppError> {
        let candidates = ffmpeg_candidates()?;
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
            let version = match probe_version(&candidate, "FFmpeg") {
                Ok(version) => version,
                Err(error) => {
                    failures.push(format!("{} ({})", candidate.display(), error.message));
                    continue;
                }
            };
            let Some(ffprobe) = find_ffprobe(&candidate) else {
                failures.push(format!(
                    "{} (ffprobe was not found next to it or on PATH)",
                    candidate.display()
                ));
                continue;
            };
            match probe_version(&ffprobe, "ffprobe") {
                Ok(_) => {
                    return Ok(Self {
                        ffmpeg: candidate,
                        ffprobe,
                        version,
                    });
                }
                Err(error) => failures.push(format!("{} ({})", ffprobe.display(), error.message)),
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
                "FFmpeg was not found. FFmpeg-based tools need a local FFmpeg installation \
                 with ffprobe (it is not bundled). Install FFmpeg and reopen this tool, or set \
                 OMNITOOLS_FFMPEG_PATH to the ffmpeg executable. {detail}"
            ),
        ))
    }

    pub fn ffmpeg_path(&self) -> &Path {
        &self.ffmpeg
    }

    pub fn ffprobe_path(&self) -> &Path {
        &self.ffprobe
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn info(&self) -> FfmpegEngineInfo {
        FfmpegEngineInfo {
            available: true,
            ffmpeg_path: Some(self.ffmpeg_path().to_path_buf()),
            ffprobe_path: Some(self.ffprobe_path().to_path_buf()),
            version: Some(self.version().to_string()),
            message: None,
        }
    }

    /// Runs ffprobe and returns its JSON document. Shared by audio tag reads
    /// and full video metadata inspection.
    pub fn probe_json(&self, path: &Path) -> Result<Value, AppError> {
        let capture_dir = tempfile::tempdir()
            .map_err(|error| AppError::new(AppErrorCode::Io, format!("temp dir: {error}")))?;
        let mut command = hidden_command(&self.ffprobe);
        command
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(path);
        let result = run_command(
            "ffprobe",
            command,
            PROBE_TIMEOUT,
            None,
            Some(capture_dir.path()),
        )?;
        if !result.status.success() {
            let detail = stderr_tail(&result.stderr, ERROR_MAX_LINES, ERROR_MAX_CHARS);
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!(
                    "could not read {}: {}",
                    path.display(),
                    if detail.is_empty() {
                        "ffprobe reported no details"
                    } else {
                        &detail
                    }
                ),
            ));
        }
        serde_json::from_str(&result.stdout).map_err(|error| {
            AppError::new(
                AppErrorCode::Io,
                format!(
                    "ffprobe returned unreadable JSON for {}: {error}",
                    path.display()
                ),
            )
        })
    }
}

fn ffmpeg_candidates() -> Result<Vec<PathBuf>, AppError> {
    if let Some(raw) = std::env::var_os("OMNITOOLS_FFMPEG_PATH") {
        let path = PathBuf::from(raw);
        if path.as_os_str().is_empty() {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                "OMNITOOLS_FFMPEG_PATH is set but empty",
            ));
        }
        return Ok(vec![path]);
    }

    let mut candidates = Vec::new();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in FFMPEG_NAMES {
                candidates.push(dir.join(name));
            }
        }
    }
    for dir in standard_bin_dirs() {
        for name in FFMPEG_NAMES {
            candidates.push(dir.join(name));
        }
    }
    Ok(candidates)
}

fn find_ffprobe(ffmpeg: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(parent) = ffmpeg.parent() {
        for name in FFPROBE_NAMES {
            candidates.push(parent.join(name));
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for name in FFPROBE_NAMES {
                candidates.push(dir.join(name));
            }
        }
    }
    for dir in standard_bin_dirs() {
        for name in FFPROBE_NAMES {
            candidates.push(dir.join(name));
        }
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

#[cfg(windows)]
const FFMPEG_NAMES: &[&str] = &["ffmpeg.exe"];
#[cfg(not(windows))]
const FFMPEG_NAMES: &[&str] = &["ffmpeg"];
#[cfg(windows)]
const FFPROBE_NAMES: &[&str] = &["ffprobe.exe"];
#[cfg(not(windows))]
const FFPROBE_NAMES: &[&str] = &["ffprobe"];

/// Directories worth checking after `PATH`. Windows covers WinGet, Scoop,
/// Chocolatey and the common manual install roots; Unix covers distro paths,
/// Snap and Homebrew.
#[cfg(windows)]
fn standard_bin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(root) = std::env::var_os(var) {
            dirs.push(PathBuf::from(root).join("ffmpeg").join("bin"));
        }
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local = PathBuf::from(local);
        dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        dirs.extend(winget_bin_dirs(
            &local.join("Microsoft").join("WinGet").join("Packages"),
        ));
    }
    if let Some(home) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(home).join("scoop").join("shims"));
    }
    dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
    dirs.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin"));
    dirs
}

#[cfg(windows)]
fn winget_bin_dirs(packages: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(packages) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.contains("ffmpeg") {
            continue;
        }
        // Some packages keep bin/ at the top; gyan.dev builds nest a version
        // directory. Both layouts are cheap to check.
        dirs.push(entry.path().join("bin"));
        let Ok(children) = std::fs::read_dir(entry.path()) else {
            continue;
        };
        for child in children.flatten() {
            if child.path().is_dir() {
                dirs.push(child.path().join("bin"));
            }
        }
    }
    dirs.sort();
    dirs
}

#[cfg(not(windows))]
fn standard_bin_dirs() -> Vec<PathBuf> {
    [
        "/usr/bin",
        "/usr/local/bin",
        "/snap/bin",
        "/opt/homebrew/bin",
        "/opt/local/bin",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

fn probe_version(program: &Path, label: &str) -> Result<String, AppError> {
    let capture_dir = tempfile::tempdir()
        .map_err(|error| AppError::new(AppErrorCode::Io, format!("temp dir: {error}")))?;
    let mut command = hidden_command(program);
    command.arg("-version");
    let result = run_command(
        label,
        command,
        VERSION_TIMEOUT,
        None,
        Some(capture_dir.path()),
    )?;
    if !result.status.success() {
        return Err(AppError::new(
            AppErrorCode::Io,
            format!("-version probe failed with {}", result.status),
        ));
    }
    let output = if result.stdout.trim().is_empty() {
        result.stderr
    } else {
        result.stdout
    };
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && line.to_ascii_lowercase().contains("version"))
        .or_else(|| output.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or("version output unavailable");
    Ok(line.chars().take(200).collect())
}
