//! Shared child-process runner for optional external engines (M8/M10).
//!
//! LibreOffice and FFmpeg are *system installations*, never bundled
//! dependencies. Both are driven through the same synchronous spawn-and-poll
//! loop so cancellation and timeouts are real: a stuck engine is killed, never
//! waited on forever. Output is captured to files (not pipes) to avoid
//! pipe-buffer deadlocks from child processes that inherit handles.

use crate::error::{AppError, AppErrorCode};
use std::fs::File;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) struct ProcessResult {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Builds a command that never flashes a console window on Windows. GUI apps
/// (LibreOffice, FFmpeg) are headless here, so the window would be pure noise.
pub(crate) fn hidden_command(program: &Path) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new(program);
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new(program)
    }
}

/// Spawns and polls a process so cancellation and timeouts are real.
///
/// `label` names the engine in error messages ("LibreOffice", "FFmpeg", …).
/// When `capture_dir` is set, stdout/stderr are written to `stdout.log` and
/// `stderr.log` inside it and read back after exit; otherwise they are
/// discarded. Callers that need diagnostics pass a per-run directory.
pub(crate) fn run_command(
    label: &str,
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
            format!("could not start {label} at {program}: {error}"),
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
                    format!("could not wait for {label} at {program}: {error}"),
                ));
            }
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "{label} did not finish within {} seconds — the file may be too large \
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
            format!("could not collect {label}'s exit status: {error}"),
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

/// Returns a short human-readable tail of an engine's stderr, used in per-file
/// errors. Never empty when there was *some* output, so failures stay honest.
pub(crate) fn stderr_tail(stderr: &str, max_lines: usize, max_chars: usize) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let start = lines.len().saturating_sub(max_lines);
    let joined = lines[start..].join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else {
        let mut truncated: String = joined.chars().take(max_chars).collect();
        truncated.push('…');
        truncated
    }
}
