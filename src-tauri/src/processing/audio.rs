//! Local audio tools (M10) driven by a **system-installed FFmpeg**.
//!
//! FFmpeg is an external executable — LGPL/GPL builds are never bundled and
//! never a Cargo dependency. Detection happens at runtime: explicit
//! `OMNITOOLS_FFMPEG_PATH` override, then `PATH`, then standard install
//! locations. Every candidate (and its sibling `ffprobe`) is probed with
//! `-version`; merely existing on disk is not enough. A missing engine is an
//! honest per-file error / availability banner, never a fake result.
//!
//! Architecture follows `docconv.rs` / `imaging.rs`: no Tauri types, staged
//! (temp) outputs, real cancellation and timeouts through
//! [`crate::processing::exec`], sequential execution (FFmpeg already
//! multi-threads internally), and an injectable [`AudioInvoker`] so unit tests
//! never need the real engine.
//!
//! Scope: one tool per job, not one per format pair —
//! [`AudioOp::Convert`], [`AudioOp::Compress`], [`AudioOp::Trim`],
//! [`AudioOp::Metadata`] (ID3/Vorbis read + write), and [`AudioOp::Extract`]
//! (first audio track from a video file).

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use crate::processing::exec::{hidden_command, run_command, stderr_tail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// The shared, runtime-detected system FFmpeg engine (see
/// `processing/ffmpeg.rs`). Audio keeps these public names for its existing
/// command shells and tests.
pub use crate::processing::ffmpeg::{
    FfmpegEngine as AudioEngine, FfmpegEngineInfo as AudioEngineInfo,
};

/// Inputs accepted by conversion, compression, trimming and tag writing.
pub const AUDIO_INPUT_EXTENSIONS: &[&str] = &[
    "mp3", "wav", "ogg", "oga", "opus", "flac", "m4a", "m4b", "aac", "wma", "aiff", "aif", "alac",
    "mp2", "ac3", "amr",
];

/// Inputs accepted by audio extraction. Audio-only files are deliberately not
/// listed: extracting from an audio file is conversion, handled by its tool.
pub use crate::processing::ffmpeg::VIDEO_INPUT_EXTENSIONS;

/// Hard bound per file. Audio encodes are fast; this exists so a stuck engine
/// can never wedge the app forever.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);

const ERROR_MAX_LINES: usize = 4;
const ERROR_MAX_CHARS: usize = 600;

static STAGED_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_staged_id() -> String {
    let n = STAGED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("staged-audio-{n}")
}

// ---------- operations and wire model ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioOp {
    Convert,
    Compress,
    Trim,
    Metadata,
    Extract,
}

impl AudioOp {
    pub fn input_extensions(self) -> &'static [&'static str] {
        match self {
            Self::Convert | Self::Compress | Self::Trim | Self::Metadata => AUDIO_INPUT_EXTENSIONS,
            Self::Extract => VIDEO_INPUT_EXTENSIONS,
        }
    }

    /// Human label used when a file has the wrong type for this tool.
    pub fn label(self) -> &'static str {
        match self {
            Self::Convert => "audio conversion",
            Self::Compress => "compression",
            Self::Trim => "trimming",
            Self::Metadata => "tag writing",
            Self::Extract => "audio extraction",
        }
    }

    /// Verb used in FFmpeg failure messages.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Convert => "convert",
            Self::Compress => "compress",
            Self::Trim => "trim",
            Self::Metadata => "write tags to",
            Self::Extract => "extract audio from",
        }
    }
}

/// Output containers this module can encode. Every one is widely available in
/// ordinary FFmpeg builds; a build without a codec still fails honestly with
/// FFmpeg's own "unknown encoder" message surfaced in the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioFormat {
    Mp3,
    Wav,
    Ogg,
    Flac,
    M4a,
}

impl AudioFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3",
            Self::Wav => "wav",
            Self::Ogg => "ogg",
            Self::Flac => "flac",
            Self::M4a => "m4a",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "MP3",
            Self::Wav => "WAV",
            Self::Ogg => "OGG",
            Self::Flac => "FLAC",
            Self::M4a => "M4A",
        }
    }

    pub fn supports_bitrate(self) -> bool {
        matches!(self, Self::Mp3 | Self::Ogg | Self::M4a)
    }

    pub fn default_bitrate_kbps(self) -> Option<u32> {
        match self {
            Self::Mp3 | Self::M4a => Some(192),
            Self::Ogg => Some(160),
            Self::Wav | Self::Flac => None,
        }
    }

    /// Exact codec arguments. Lossless containers ignore bitrate; lossy ones
    /// fall back to their documented default when the user did not choose one.
    fn encoder_args(self, bitrate_kbps: Option<u32>) -> Vec<String> {
        let bitrate = bitrate_kbps.or_else(|| self.default_bitrate_kbps());
        match self {
            Self::Mp3 => vec![
                "-c:a".into(),
                "libmp3lame".into(),
                "-b:a".into(),
                format!("{}k", bitrate.unwrap_or(192)),
            ],
            Self::Wav => vec!["-c:a".into(), "pcm_s16le".into()],
            Self::Ogg => vec![
                "-c:a".into(),
                "libvorbis".into(),
                "-b:a".into(),
                format!("{}k", bitrate.unwrap_or(160)),
            ],
            Self::Flac => vec!["-c:a".into(), "flac".into()],
            Self::M4a => vec![
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                format!("{}k", bitrate.unwrap_or(192)),
            ],
        }
    }
}

/// Metadata fields written by [`AudioOp::Metadata`]. `Some("")` deliberately
/// clears a tag; FFmpeg receives `-metadata key=`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<String>,
    pub track: Option<String>,
    pub genre: Option<String>,
    pub comment: Option<String>,
}

impl AudioTags {
    fn from_probe(tags: &BTreeMap<String, String>) -> Self {
        let get = |keys: &[&str]| {
            keys.iter()
                .find_map(|key| tags.get(*key).cloned())
                .filter(|value| !value.trim().is_empty())
        };
        Self {
            title: get(&["title"]),
            artist: get(&["artist"]),
            album: get(&["album"]),
            album_artist: get(&["album_artist", "albumartist"]),
            year: get(&["date", "year"]),
            track: get(&["track"]),
            genre: get(&["genre"]),
            comment: get(&["comment", "description"]),
        }
    }

    /// FFmpeg `-metadata` pairs in a stable order. Empty strings are included
    /// on purpose so the writer can clear an existing tag.
    fn metadata_pairs(&self) -> Vec<(&'static str, &str)> {
        let mut pairs = Vec::new();
        for (key, value) in [
            ("title", self.title.as_deref()),
            ("artist", self.artist.as_deref()),
            ("album", self.album.as_deref()),
            ("album_artist", self.album_artist.as_deref()),
            ("date", self.year.as_deref()),
            ("track", self.track.as_deref()),
            ("genre", self.genre.as_deref()),
            ("comment", self.comment.as_deref()),
        ] {
            if let Some(value) = value {
                pairs.push((key, value));
            }
        }
        pairs
    }

    fn is_all_empty(&self) -> bool {
        [
            self.title.as_deref(),
            self.artist.as_deref(),
            self.album.as_deref(),
            self.album_artist.as_deref(),
            self.year.as_deref(),
            self.track.as_deref(),
            self.genre.as_deref(),
            self.comment.as_deref(),
        ]
        .iter()
        .flatten()
        .all(|value| value.trim().is_empty())
    }
}

/// One request across IPC — camelCase JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioRequest {
    pub op: AudioOp,
    #[serde(default)]
    pub format: Option<AudioFormat>,
    #[serde(default)]
    pub bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub sample_rate_hz: Option<u32>,
    #[serde(default)]
    pub start_seconds: Option<f64>,
    #[serde(default)]
    pub end_seconds: Option<f64>,
    #[serde(default)]
    pub tags: Option<AudioTags>,
}

impl AudioRequest {
    /// Backend validation — the UI is not trusted to clamp values.
    pub fn validate(&self) -> Result<(), AppError> {
        match self.op {
            AudioOp::Convert | AudioOp::Extract => {
                if self.format.is_none() {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "choose an output format for this tool",
                    ));
                }
            }
            AudioOp::Trim => {
                let start = self.start_seconds.ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "a trim start is required")
                })?;
                let end = self.end_seconds.ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "a trim end is required")
                })?;
                if !start.is_finite() || start < 0.0 {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "the trim start must be zero or a positive number of seconds",
                    ));
                }
                if !end.is_finite() || end <= start {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "the trim end must be greater than the start",
                    ));
                }
            }
            AudioOp::Compress => {}
            AudioOp::Metadata => {
                let tags = self.tags.as_ref().ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "no tag values were supplied")
                })?;
                if tags.is_all_empty() {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "enter at least one tag value so the write is intentional",
                    ));
                }
            }
        }

        if let Some(bitrate) = self.bitrate_kbps
            && !(32..=320).contains(&bitrate)
        {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("bitrate must be between 32 and 320 kbps (got {bitrate})"),
            ));
        }
        if let Some(rate) = self.sample_rate_hz
            && !(8_000..=192_000).contains(&rate)
        {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("sample rate must be between 8000 and 192000 Hz (got {rate})"),
            ));
        }
        Ok(())
    }
}

// ---------- probing ----------

/// The honest facts ffprobe can report for one media file.
#[derive(Debug, Clone)]
pub struct ProbeInfo {
    pub duration_seconds: Option<f64>,
    pub has_audio: bool,
    pub codec: Option<String>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    /// Lowercased tag keys (format tags plus the first audio stream's tags).
    pub tags: BTreeMap<String, String>,
}

/// One engine invocation for a single input. Tests substitute a fake that
/// writes fixture bytes, so the batch logic is fully testable without FFmpeg.
pub trait AudioInvoker: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<ProbeInfo, AppError>;

    fn process(
        &self,
        input: &Path,
        output: &Path,
        request: &AudioRequest,
        plan: &OutputPlan,
        cancel: &AtomicBool,
    ) -> Result<(), AppError>;
}

/// Resolved output container/codec for one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputPlan {
    pub extension: String,
    pub format: Option<AudioFormat>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
}

impl AudioInvoker for AudioEngine {
    fn inspect(&self, path: &Path) -> Result<ProbeInfo, AppError> {
        let value = self.probe_json(path)?;
        Ok(parse_probe_value(&value))
    }

    fn process(
        &self,
        input: &Path,
        output: &Path,
        request: &AudioRequest,
        plan: &OutputPlan,
        cancel: &AtomicBool,
    ) -> Result<(), AppError> {
        let capture_dir = tempfile::tempdir()
            .map_err(|error| AppError::new(AppErrorCode::Io, format!("temp dir: {error}")))?;
        let mut command = hidden_command(self.ffmpeg_path());
        for arg in ffmpeg_args(input, output, request, plan) {
            command.arg(arg);
        }
        let result = run_command(
            "FFmpeg",
            command,
            JOB_TIMEOUT,
            Some(cancel),
            Some(capture_dir.path()),
        )?;
        if !result.status.success() {
            return Err(ffmpeg_error(input, request.op, &result.stderr));
        }
        Ok(())
    }
}

#[cfg(test)]
fn parse_probe_json(raw: &str, path: &Path) -> Result<ProbeInfo, AppError> {
    let value: Value = serde_json::from_str(raw).map_err(|error| {
        AppError::new(
            AppErrorCode::Io,
            format!(
                "ffprobe returned unreadable JSON for {}: {error}",
                path.display()
            ),
        )
    })?;
    Ok(parse_probe_value(&value))
}

fn parse_probe_value(value: &Value) -> ProbeInfo {
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let audio = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));
    let has_audio = audio.is_some();

    let mut tags = BTreeMap::new();
    if let Some(format_tags) = value
        .get("format")
        .and_then(|format| format.get("tags"))
        .and_then(Value::as_object)
    {
        collect_tags(format_tags, &mut tags, false);
    }
    if let Some(stream_tags) = audio
        .and_then(|stream| stream.get("tags"))
        .and_then(Value::as_object)
    {
        collect_tags(stream_tags, &mut tags, true);
    }

    let duration_seconds = value
        .get("format")
        .and_then(|format| format.get("duration"))
        .and_then(json_f64)
        .or_else(|| {
            audio
                .and_then(|stream| stream.get("duration"))
                .and_then(json_f64)
        })
        .filter(|duration| duration.is_finite() && *duration >= 0.0);

    let bitrate_kbps = value
        .get("format")
        .and_then(|format| format.get("bit_rate"))
        .and_then(json_u64)
        .or_else(|| {
            audio
                .and_then(|stream| stream.get("bit_rate"))
                .and_then(json_u64)
        })
        .map(|bps| u32::try_from(bps / 1000).unwrap_or(u32::MAX));

    ProbeInfo {
        duration_seconds,
        has_audio,
        codec: audio
            .and_then(|stream| stream.get("codec_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        sample_rate_hz: audio
            .and_then(|stream| stream.get("sample_rate"))
            .and_then(json_u32),
        channels: audio
            .and_then(|stream| stream.get("channels"))
            .and_then(json_u32),
        bitrate_kbps,
        tags,
    }
}

fn collect_tags(
    object: &serde_json::Map<String, Value>,
    tags: &mut BTreeMap<String, String>,
    keep_existing: bool,
) {
    for (key, value) in object {
        let Some(text) = value.as_str() else {
            continue;
        };
        let key = key.to_ascii_lowercase();
        if keep_existing {
            tags.entry(key).or_insert_with(|| text.to_string());
        } else {
            tags.insert(key, text.to_string());
        }
    }
}

fn json_f64(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|text| text.parse::<f64>().ok()))
}

fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|text| text.parse::<u64>().ok()))
}

fn json_u32(value: &Value) -> Option<u32> {
    json_u64(value).and_then(|number| u32::try_from(number).ok())
}

// ---------- FFmpeg arguments ----------

fn ffmpeg_args(
    input: &Path,
    output: &Path,
    request: &AudioRequest,
    plan: &OutputPlan,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];

    // Input-side seeking lands on the requested timestamp for re-encoded
    // audio; `-t` after `-i` bounds the output duration.
    if request.op == AudioOp::Trim
        && let Some(start) = request.start_seconds
    {
        args.push("-ss".into());
        args.push(format!("{start}").into());
    }
    args.push("-i".into());
    args.push(input.as_os_str().to_owned());

    if request.op == AudioOp::Trim
        && let (Some(start), Some(end)) = (request.start_seconds, request.end_seconds)
    {
        args.push("-t".into());
        args.push(format!("{}", end - start).into());
    }

    if request.op == AudioOp::Metadata {
        // Copy every stream (cover art included) and rewrite only the tags.
        args.push("-map".into());
        args.push("0".into());
        args.push("-c".into());
        args.push("copy".into());
        args.push("-map_metadata".into());
        args.push("0".into());
        if let Some(tags) = &request.tags {
            for (key, value) in tags.metadata_pairs() {
                args.push("-metadata".into());
                args.push(format!("{key}={value}").into());
            }
        }
    } else {
        args.push("-map".into());
        args.push("0:a:0".into());
        args.push("-vn".into());
        args.push("-sn".into());
        args.push("-dn".into());
        if let Some(format) = plan.format {
            for arg in format.encoder_args(plan.bitrate_kbps) {
                args.push(arg.into());
            }
        }
        if let Some(rate) = plan.sample_rate_hz {
            args.push("-ar".into());
            args.push(rate.to_string().into());
        }
    }

    args.push(output.as_os_str().to_owned());
    args
}

fn ffmpeg_error(input: &Path, op: AudioOp, stderr: &str) -> AppError {
    let detail = stderr_tail(stderr, ERROR_MAX_LINES, ERROR_MAX_CHARS);
    let lower = stderr.to_ascii_lowercase();
    let code = if lower.contains("unknown encoder")
        || lower.contains("matches no streams")
        || lower.contains("does not contain any stream")
        || lower.contains("invalid data found")
        || lower.contains("moov atom not found")
        || lower.contains("could not find codec parameters")
    {
        AppErrorCode::InvalidInput
    } else {
        AppErrorCode::Io
    };
    AppError::new(
        code,
        format!(
            "FFmpeg could not {} {}: {}",
            op.verb(),
            input.display(),
            if detail.is_empty() {
                "the engine reported no details"
            } else {
                &detail
            }
        ),
    )
}

// ---------- output planning ----------

fn extension_of(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// Containers where FFmpeg can rewrite tags without touching the audio data.
fn metadata_writable(extension: &str) -> bool {
    matches!(
        extension,
        "mp3" | "ogg" | "oga" | "opus" | "flac" | "m4a" | "m4b" | "wav"
    )
}

/// Keeps lossy sources in their family; lossless (or exotic) sources become
/// MP3, which is the only honest way to shrink them.
fn compress_target(extension: &str) -> AudioFormat {
    match extension {
        "mp3" => AudioFormat::Mp3,
        "ogg" | "oga" | "opus" => AudioFormat::Ogg,
        "m4a" | "m4b" | "aac" => AudioFormat::M4a,
        _ => AudioFormat::Mp3,
    }
}

fn format_for_extension(extension: &str) -> Option<AudioFormat> {
    match extension {
        "mp3" => Some(AudioFormat::Mp3),
        "wav" => Some(AudioFormat::Wav),
        "ogg" | "oga" | "opus" => Some(AudioFormat::Ogg),
        "flac" => Some(AudioFormat::Flac),
        "m4a" | "m4b" | "aac" => Some(AudioFormat::M4a),
        _ => None,
    }
}

/// Resolves the output container/codec and the filename suffix for one input.
fn plan_for(path: &Path, request: &AudioRequest) -> Result<(OutputPlan, &'static str), AppError> {
    let extension = extension_of(path);
    match request.op {
        AudioOp::Convert | AudioOp::Extract => {
            let format = request.format.ok_or_else(|| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    "choose an output format for this tool",
                )
            })?;
            Ok((
                OutputPlan {
                    extension: format.extension().to_string(),
                    format: Some(format),
                    // Lossless containers ignore bitrate; drop an irrelevant
                    // value instead of carrying it into the plan.
                    bitrate_kbps: if format.supports_bitrate() {
                        request.bitrate_kbps
                    } else {
                        None
                    },
                    sample_rate_hz: request.sample_rate_hz,
                },
                "",
            ))
        }
        AudioOp::Compress => {
            let format = compress_target(&extension);
            Ok((
                OutputPlan {
                    extension: format.extension().to_string(),
                    format: Some(format),
                    bitrate_kbps: request.bitrate_kbps.or(Some(128)),
                    sample_rate_hz: request.sample_rate_hz,
                },
                "",
            ))
        }
        AudioOp::Trim => {
            if extension.is_empty() {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{}: the file has no extension to preserve", path.display()),
                ));
            }
            let format = format_for_extension(&extension);
            Ok((
                OutputPlan {
                    extension: extension.clone(),
                    bitrate_kbps: request
                        .bitrate_kbps
                        .or_else(|| format.and_then(AudioFormat::default_bitrate_kbps)),
                    format,
                    sample_rate_hz: request.sample_rate_hz,
                },
                "-trimmed",
            ))
        }
        AudioOp::Metadata => {
            if !metadata_writable(&extension) {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!(
                        "{}: this container cannot store tags reliably. Convert it to MP3, \
                         OGG, FLAC, M4A or WAV first.",
                        path.display()
                    ),
                ));
            }
            Ok((
                OutputPlan {
                    extension,
                    format: None,
                    bitrate_kbps: None,
                    sample_rate_hz: None,
                },
                "",
            ))
        }
    }
}

// ---------- outcome + hooks ----------

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AudioOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        path: PathBuf,
        output_path: PathBuf,
        staged_file_id: String,
        input_size_bytes: u64,
        output_size_bytes: u64,
        format: String,
        /// `None` when ffprobe cannot determine it — never a fabricated zero.
        duration_seconds: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    Failed { path: PathBuf, error: AppError },
    #[serde(rename_all = "camelCase")]
    Canceled { path: PathBuf },
}

pub type AudioStartedHook = Arc<dyn Fn(usize, &Path) + Send + Sync>;
pub type AudioFinishedHook = Arc<dyn Fn(usize, &Path, &AudioOutcome) + Send + Sync>;

pub struct AudioHooks {
    pub on_started: AudioStartedHook,
    pub on_finished: AudioFinishedHook,
}

// ---------- batch runner ----------

/// Processes every input sequentially. Per-file failures never abort the
/// batch; once cancellation is requested, pending files and the in-flight file
/// become `Canceled`. Completed and failed files keep their state.
pub fn audio_batch(
    paths: &[PathBuf],
    output_dir: &Path,
    request: &AudioRequest,
    engine: &dyn AudioInvoker,
    cancel: Arc<AtomicBool>,
    hooks: Arc<AudioHooks>,
) -> Vec<AudioOutcome> {
    if paths.is_empty() {
        return Vec::new();
    }

    if let Err(error) = request.validate() {
        return paths
            .iter()
            .map(|path| AudioOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect();
    }

    if let Err(error) = std::fs::create_dir_all(output_dir) {
        return paths
            .iter()
            .map(|path| AudioOutcome::Failed {
                path: path.clone(),
                error: AppError::from_io_with_path(&error, output_dir),
            })
            .collect();
    }

    let stems = assign_output_stems(paths);
    let mut outcomes = Vec::with_capacity(paths.len());

    for (index, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let outcome = AudioOutcome::Canceled { path: path.clone() };
            (hooks.on_finished)(index, path, &outcome);
            outcomes.push(outcome);
            continue;
        }

        (hooks.on_started)(index, path);
        let outcome = run_one(path, output_dir, &stems[index], request, engine, &cancel);
        (hooks.on_finished)(index, path, &outcome);
        outcomes.push(outcome);
    }

    outcomes
}

fn run_one(
    path: &Path,
    output_dir: &Path,
    stem: &str,
    request: &AudioRequest,
    engine: &dyn AudioInvoker,
    cancel: &AtomicBool,
) -> AudioOutcome {
    match process_one(path, output_dir, stem, request, engine, cancel) {
        Ok((output_path, format, duration_seconds)) => {
            let output_size_bytes = std::fs::metadata(&output_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            AudioOutcome::Completed {
                path: path.to_path_buf(),
                output_path,
                staged_file_id: next_staged_id(),
                input_size_bytes: std::fs::metadata(path)
                    .map(|metadata| metadata.len())
                    .unwrap_or(0),
                output_size_bytes,
                format,
                duration_seconds,
            }
        }
        Err(error) if error.code == AppErrorCode::Canceled || cancel.load(Ordering::Relaxed) => {
            AudioOutcome::Canceled {
                path: path.to_path_buf(),
            }
        }
        Err(error) => AudioOutcome::Failed {
            path: path.to_path_buf(),
            error,
        },
    }
}

fn process_one(
    path: &Path,
    output_dir: &Path,
    stem: &str,
    request: &AudioRequest,
    engine: &dyn AudioInvoker,
    cancel: &AtomicBool,
) -> Result<(PathBuf, String, Option<f64>), AppError> {
    let extension = extension_of(path);
    if !request.op.input_extensions().contains(&extension.as_str()) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: not a supported {} input — expected: {}",
                path.display(),
                request.op.label(),
                request.op.input_extensions().join(", ")
            ),
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let probe = engine.inspect(path)?;
    if !probe.has_audio {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("{} does not contain an audio track", path.display()),
        ));
    }
    if request.op == AudioOp::Trim
        && let (Some(start), Some(duration)) = (request.start_seconds, probe.duration_seconds)
        && start >= duration
    {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: trim start {:.2}s is at or beyond the end of the file ({:.2}s)",
                path.display(),
                start,
                duration
            ),
        ));
    }

    let (plan, suffix) = plan_for(path, request)?;
    let output_path = output_dir.join(format!("{stem}{suffix}.{}", plan.extension));

    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }
    if let Err(error) = engine.process(path, &output_path, request, &plan, cancel) {
        let _ = std::fs::remove_file(&output_path);
        return Err(error);
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_file(&output_path);
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let size = std::fs::metadata(&output_path)
        .map_err(|error| AppError::from_io_with_path(&error, &output_path))?
        .len();
    if size == 0 {
        let _ = std::fs::remove_file(&output_path);
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "FFmpeg reported success but produced an empty file for {}",
                path.display()
            ),
        ));
    }

    // Trust nothing: the produced file must be readable and carry audio.
    let output_info = match engine.inspect(&output_path) {
        Ok(info) => info,
        Err(error) => {
            let _ = std::fs::remove_file(&output_path);
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "FFmpeg finished but the output could not be read: {}",
                    error.message
                ),
            ));
        }
    };
    if !output_info.has_audio {
        let _ = std::fs::remove_file(&output_path);
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "FFmpeg finished but produced no audio stream for {}",
                path.display()
            ),
        ));
    }

    let format = plan
        .format
        .map(|format| format.label().to_string())
        .unwrap_or_else(|| plan.extension.to_ascii_uppercase());
    Ok((output_path, format, output_info.duration_seconds))
}

// ---------- metadata inspection ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioMetadataEntry {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioMetadataReport {
    pub path: PathBuf,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub format: String,
    pub duration_seconds: Option<f64>,
    pub bitrate_kbps: Option<u32>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub codec: Option<String>,
    pub tags: AudioTags,
    pub entries: Vec<AudioMetadataEntry>,
    /// Whether [`AudioOp::Metadata`] can write tags to this container.
    pub writable: bool,
    pub note: Option<String>,
    pub error: Option<AppError>,
}

impl AudioMetadataReport {
    pub(crate) fn failed(path: &Path, error: AppError) -> Self {
        let extension = extension_of(path);
        Self {
            path: path.to_path_buf(),
            file_name: display_name(path),
            file_size_bytes: 0,
            format: if extension.is_empty() {
                String::from("Audio")
            } else {
                extension.to_ascii_uppercase()
            },
            duration_seconds: None,
            bitrate_kbps: None,
            sample_rate_hz: None,
            channels: None,
            codec: None,
            tags: AudioTags::default(),
            entries: Vec::new(),
            writable: false,
            note: None,
            error: Some(error),
        }
    }
}

/// Reads metadata for every input. Failures are per-file reports, not a batch
/// rejection, so one corrupt file never hides the others.
pub fn inspect_metadata(paths: &[String], engine: &dyn AudioInvoker) -> Vec<AudioMetadataReport> {
    paths
        .iter()
        .map(|raw| {
            let path = PathBuf::from(raw);
            let extension = extension_of(&path);
            if let Err(error) = validate_read_path(&path) {
                return AudioMetadataReport::failed(&path, error);
            }
            let file_size_bytes = std::fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            let probe = match engine.inspect(&path) {
                Ok(probe) => probe,
                Err(error) => return AudioMetadataReport::failed(&path, error),
            };
            let writable = metadata_writable(&extension);
            let entries = probe
                .tags
                .iter()
                .map(|(key, value)| AudioMetadataEntry {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect();
            AudioMetadataReport {
                path: path.clone(),
                file_name: display_name(&path),
                file_size_bytes,
                format: if extension.is_empty() {
                    String::from("Audio")
                } else {
                    extension.to_ascii_uppercase()
                },
                duration_seconds: probe.duration_seconds,
                bitrate_kbps: probe.bitrate_kbps,
                sample_rate_hz: probe.sample_rate_hz,
                channels: probe.channels,
                codec: probe.codec,
                tags: AudioTags::from_probe(&probe.tags),
                entries,
                writable,
                note: metadata_note(&extension, &probe.tags),
                error: None,
            }
        })
        .collect()
}

fn metadata_note(extension: &str, tags: &BTreeMap<String, String>) -> Option<String> {
    if !metadata_writable(extension) {
        return Some(if extension == "aac" {
            String::from(
                "AAC (ADTS) files cannot store tags reliably. Convert the file to M4A first.",
            )
        } else {
            String::from(
                "This container cannot store tags reliably. Convert to MP3, OGG, FLAC, M4A \
                 or WAV first.",
            )
        });
    }
    if tags.is_empty() {
        return Some(String::from("No embedded tags found in this file."));
    }
    None
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

// ---------- naming ----------

/// Assigns unique, filesystem-safe output stems. Collisions are grouped
/// case-insensitively (Windows FS) and suffixed `_1`, `_2`, … exactly like the
/// PDF and document batch runners.
fn assign_output_stems(paths: &[PathBuf]) -> Vec<String> {
    let mut used: BTreeMap<String, u32> = BTreeMap::new();
    paths
        .iter()
        .map(|path| {
            let raw = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("audio");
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
/// device names. Normal audio names pass through unchanged.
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
        return String::from("audio");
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

// ---------- tests ----------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    fn request(op: AudioOp) -> AudioRequest {
        AudioRequest {
            op,
            format: None,
            bitrate_kbps: None,
            sample_rate_hz: None,
            start_seconds: None,
            end_seconds: None,
            tags: None,
        }
    }

    fn os_args(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn index_of(args: &[String], needle: &str) -> usize {
        args.iter()
            .position(|arg| arg == needle)
            .unwrap_or_else(|| panic!("missing argument {needle}: {args:?}"))
    }

    // ---------- operation + format matrix ----------

    #[test]
    fn operations_advertise_the_expected_inputs() {
        for extension in ["mp3", "wav", "ogg", "flac", "m4a", "aac", "wma"] {
            assert!(AUDIO_INPUT_EXTENSIONS.contains(&extension));
        }
        for extension in ["mp4", "mkv", "mov", "webm"] {
            assert!(VIDEO_INPUT_EXTENSIONS.contains(&extension));
        }
        assert_eq!(AudioOp::Extract.input_extensions(), VIDEO_INPUT_EXTENSIONS);
        assert_eq!(AudioOp::Convert.input_extensions(), AUDIO_INPUT_EXTENSIONS);
    }

    #[test]
    fn formats_expose_the_expected_encoder_contract() {
        let mp3 = AudioFormat::Mp3.encoder_args(Some(128));
        assert_eq!(mp3, vec!["-c:a", "libmp3lame", "-b:a", "128k"]);
        assert_eq!(
            AudioFormat::Wav.encoder_args(Some(128)),
            vec!["-c:a", "pcm_s16le"]
        );
        assert_eq!(
            AudioFormat::Ogg.encoder_args(None),
            vec!["-c:a", "libvorbis", "-b:a", "160k"]
        );
        assert_eq!(AudioFormat::Flac.encoder_args(None), vec!["-c:a", "flac"]);
        assert_eq!(
            AudioFormat::M4a.encoder_args(None),
            vec!["-c:a", "aac", "-b:a", "192k"]
        );
        assert!(!AudioFormat::Wav.supports_bitrate());
        assert!(!AudioFormat::Flac.supports_bitrate());
        assert!(AudioFormat::Mp3.supports_bitrate());
    }

    // ---------- request validation ----------

    #[test]
    fn validation_rejects_out_of_range_values() {
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Mp3);
        convert.bitrate_kbps = Some(16);
        assert!(convert.validate().is_err());

        convert.bitrate_kbps = Some(128);
        convert.sample_rate_hz = Some(1);
        assert!(convert.validate().is_err());

        let mut trim = request(AudioOp::Trim);
        trim.start_seconds = Some(2.0);
        trim.end_seconds = Some(2.0);
        assert!(trim.validate().is_err());

        let mut metadata = request(AudioOp::Metadata);
        metadata.tags = Some(AudioTags::default());
        assert!(metadata.validate().is_err());

        metadata.tags = Some(AudioTags {
            title: Some("  ".into()),
            ..AudioTags::default()
        });
        assert!(metadata.validate().is_err());

        metadata.tags = Some(AudioTags {
            title: Some("Title".into()),
            ..AudioTags::default()
        });
        assert!(metadata.validate().is_ok());
    }

    #[test]
    fn extract_requires_a_format() {
        let extract = request(AudioOp::Extract);
        assert!(extract.validate().is_err());
    }

    // ---------- argument contracts ----------

    #[test]
    fn convert_arguments_map_the_first_audio_stream_and_encode() {
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Mp3);
        convert.bitrate_kbps = Some(192);
        let (plan, suffix) = plan_for(Path::new("/music/song.wav"), &convert).expect("plan");
        assert_eq!(suffix, "");
        assert_eq!(plan.extension, "mp3");
        let args = os_args(ffmpeg_args(
            Path::new("/music/song.wav"),
            Path::new("/staging/song.mp3"),
            &convert,
            &plan,
        ));
        assert_eq!(index_of(&args, "-map") + 1, index_of(&args, "0:a:0"));
        assert!(args.contains(&"-vn".to_string()));
        assert!(args.contains(&"-sn".to_string()));
        assert!(args.contains(&"-dn".to_string()));
        let codec = index_of(&args, "-c:a");
        assert_eq!(args[codec + 1], "libmp3lame");
        assert_eq!(args.last().map(String::as_str), Some("/staging/song.mp3"));
        assert!(!args.contains(&"-ss".to_string()));
    }

    #[test]
    fn trim_arguments_seek_before_input_and_bound_duration_after() {
        let mut trim = request(AudioOp::Trim);
        trim.start_seconds = Some(1.25);
        trim.end_seconds = Some(3.75);
        let (plan, suffix) = plan_for(Path::new("/music/song.flac"), &trim).expect("plan");
        assert_eq!(suffix, "-trimmed");
        assert_eq!(plan.extension, "flac");
        let args = os_args(ffmpeg_args(
            Path::new("/music/song.flac"),
            Path::new("/staging/song-trimmed.flac"),
            &trim,
            &plan,
        ));
        let seek = index_of(&args, "-ss");
        let input = index_of(&args, "-i");
        let duration = index_of(&args, "-t");
        assert!(seek < input, "seek must be an input option");
        assert!(duration > input, "duration must follow the input");
        assert_eq!(args[seek + 1], "1.25");
        assert_eq!(args[duration + 1], "2.5");
        assert!(args.last().expect("output").ends_with("song-trimmed.flac"));
    }

    #[test]
    fn metadata_arguments_copy_streams_and_write_each_supplied_tag() {
        let mut metadata = request(AudioOp::Metadata);
        metadata.tags = Some(AudioTags {
            title: Some("Title".into()),
            artist: Some("Artist".into()),
            album: None,
            album_artist: Some("Album Artist".into()),
            year: Some("2026".into()),
            track: Some("3".into()),
            genre: None,
            comment: Some(String::new()),
        });
        let (plan, _) = plan_for(Path::new("/music/song.mp3"), &metadata).expect("plan");
        let args = os_args(ffmpeg_args(
            Path::new("/music/song.mp3"),
            Path::new("/staging/song.mp3"),
            &metadata,
            &plan,
        ));
        assert_eq!(index_of(&args, "-c") + 1, index_of(&args, "copy"));
        assert_eq!(index_of(&args, "-map") + 1, index_of(&args, "0"));
        assert!(!args.contains(&"-vn".to_string()));

        let pairs: Vec<&String> = args
            .iter()
            .enumerate()
            .filter(|(index, _)| *index > 0 && args[index - 1] == "-metadata")
            .map(|(_, value)| value)
            .collect();
        assert!(pairs.contains(&&"title=Title".to_string()));
        assert!(pairs.contains(&&"artist=Artist".to_string()));
        assert!(pairs.contains(&&"album_artist=Album Artist".to_string()));
        assert!(pairs.contains(&&"date=2026".to_string()));
        assert!(pairs.contains(&&"track=3".to_string()));
        // An empty value is intentional: it clears that tag.
        assert!(pairs.contains(&&"comment=".to_string()));
        assert_eq!(pairs.len(), 6);
    }

    // ---------- planning ----------

    #[test]
    fn compress_keeps_lossy_families_and_sends_lossless_sources_to_mp3() {
        assert_eq!(compress_target("mp3"), AudioFormat::Mp3);
        assert_eq!(compress_target("ogg"), AudioFormat::Ogg);
        assert_eq!(compress_target("opus"), AudioFormat::Ogg);
        assert_eq!(compress_target("m4a"), AudioFormat::M4a);
        assert_eq!(compress_target("aac"), AudioFormat::M4a);
        assert_eq!(compress_target("flac"), AudioFormat::Mp3);
        assert_eq!(compress_target("wav"), AudioFormat::Mp3);
        assert_eq!(compress_target("wma"), AudioFormat::Mp3);
    }

    #[test]
    fn metadata_writing_is_limited_to_tag_capable_containers() {
        for extension in ["mp3", "ogg", "oga", "opus", "flac", "m4a", "m4b", "wav"] {
            assert!(
                metadata_writable(extension),
                "expected writable: {extension}"
            );
        }
        for extension in ["aac", "wma", "aiff", "amr", "mp2", "ac3"] {
            assert!(
                !metadata_writable(extension),
                "expected unwritable: {extension}"
            );
        }
    }

    #[test]
    fn output_stems_are_unique_case_insensitively() {
        let stems = assign_output_stems(&[
            PathBuf::from("C:/music/Report.mp3"),
            PathBuf::from("C:/other/report.flac"),
            PathBuf::from("C:/other/REPORT.wav"),
        ]);
        assert_eq!(stems, vec!["Report", "report_1", "REPORT_2"]);
    }

    #[test]
    fn sanitize_stem_neutralizes_illegal_and_reserved_names() {
        assert_eq!(sanitize_stem("a<b>c:d"), "a_b_c_d");
        assert_eq!(sanitize_stem("CON"), "_CON");
        assert_eq!(sanitize_stem("lpt9"), "_lpt9");
        assert_eq!(sanitize_stem("  .  "), "audio");
        assert_eq!(sanitize_stem("normal song"), "normal song");
    }

    // ---------- ffprobe parsing ----------

    #[test]
    fn probe_json_reads_duration_tags_and_the_first_audio_stream() {
        let raw = r#"{
            "streams": [
                {"codec_type": "video", "codec_name": "mpeg4"},
                {"codec_type": "audio", "codec_name": "flac", "sample_rate": "44100",
                 "channels": 2, "bit_rate": "1411200", "duration": "12.5",
                 "tags": {"artist": "Stream Artist"}}
            ],
            "format": {
                "duration": "12.500000",
                "bit_rate": "1500000",
                "tags": {"title": "Song", "ARTIST": "Format Artist", "date": "2026"}
            }
        }"#;
        let info = parse_probe_json(raw, Path::new("song.flac")).expect("parse");
        assert!(info.has_audio);
        assert_eq!(info.codec.as_deref(), Some("flac"));
        assert_eq!(info.sample_rate_hz, Some(44_100));
        assert_eq!(info.channels, Some(2));
        assert_eq!(info.bitrate_kbps, Some(1500));
        assert_eq!(info.duration_seconds, Some(12.5));
        // Format tags win over stream tags; keys are normalized lowercase.
        assert_eq!(
            info.tags.get("artist").map(String::as_str),
            Some("Format Artist")
        );
        assert_eq!(info.tags.get("title").map(String::as_str), Some("Song"));
        assert_eq!(info.tags.get("date").map(String::as_str), Some("2026"));
    }

    #[test]
    fn probe_json_marks_video_only_files_as_having_no_audio() {
        let raw = r#"{
            "streams": [{"codec_type": "video", "codec_name": "h264"}],
            "format": {"duration": "3.0"}
        }"#;
        let info = parse_probe_json(raw, Path::new("clip.mp4")).expect("parse");
        assert!(!info.has_audio);
        assert_eq!(info.codec, None);
    }

    // ---------- fake engine for batch tests ----------

    enum FakeMode {
        WriteOutput,
        WriteNothing,
        Fail,
    }

    struct FakeInvoker {
        mode: FakeMode,
        inputs_have_audio: bool,
        calls: AtomicUsize,
        outputs: Mutex<HashSet<PathBuf>>,
        plans: Mutex<Vec<OutputPlan>>,
    }

    impl FakeInvoker {
        fn new(mode: FakeMode) -> Self {
            Self {
                mode,
                inputs_have_audio: true,
                calls: AtomicUsize::new(0),
                outputs: Mutex::new(HashSet::new()),
                plans: Mutex::new(Vec::new()),
            }
        }

        fn without_audio(mut self) -> Self {
            self.inputs_have_audio = false;
            self
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl AudioInvoker for FakeInvoker {
        fn inspect(&self, path: &Path) -> Result<ProbeInfo, AppError> {
            let outputs = self.outputs.lock().unwrap();
            let is_output = outputs.contains(path);
            Ok(ProbeInfo {
                duration_seconds: Some(if is_output { 1.0 } else { 2.0 }),
                has_audio: self.inputs_have_audio || is_output,
                codec: Some(String::from("flac")),
                sample_rate_hz: Some(44_100),
                channels: Some(2),
                bitrate_kbps: Some(192),
                tags: BTreeMap::new(),
            })
        }

        fn process(
            &self,
            _input: &Path,
            output: &Path,
            _request: &AudioRequest,
            plan: &OutputPlan,
            _cancel: &AtomicBool,
        ) -> Result<(), AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.plans.lock().unwrap().push(plan.clone());
            match self.mode {
                FakeMode::WriteOutput => {
                    std::fs::write(output, b"fake-audio").expect("write fake output");
                    self.outputs.lock().unwrap().insert(output.to_path_buf());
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

    fn test_hooks() -> (Arc<AudioHooks>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let started_clone = Arc::clone(&started);
        let finished_clone = Arc::clone(&finished);
        (
            Arc::new(AudioHooks {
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
        engine: &dyn AudioInvoker,
        request: &AudioRequest,
        paths: &[PathBuf],
        cancel: Arc<AtomicBool>,
    ) -> (
        Vec<AudioOutcome>,
        tempfile::TempDir,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let staging = tempfile::tempdir().expect("staging");
        let (hooks, started, finished) = test_hooks();
        let outcomes = audio_batch(paths, staging.path(), request, engine, cancel, hooks);
        (outcomes, staging, started, finished)
    }

    #[test]
    fn completed_outcome_reports_real_sizes_and_duration() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("Song.wav");
        std::fs::write(&source, b"source-bytes").expect("source");
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Flac);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, staging, started, finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 1);
        assert_eq!(started.load(Ordering::Relaxed), 1);
        assert_eq!(finished.load(Ordering::Relaxed), 1);
        assert_eq!(outcomes.len(), 1);
        match &outcomes[0] {
            AudioOutcome::Completed {
                path,
                output_path,
                staged_file_id,
                input_size_bytes,
                output_size_bytes,
                format,
                duration_seconds,
            } => {
                assert_eq!(path, &source);
                assert!(output_path.starts_with(staging.path()));
                assert!(output_path.ends_with("Song.flac"));
                assert!(!staged_file_id.is_empty());
                assert_eq!(*input_size_bytes, 12);
                assert_eq!(*output_size_bytes, 10);
                assert_eq!(format, "FLAC");
                assert_eq!(*duration_seconds, Some(1.0));
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn failures_do_not_stop_the_rest_of_the_batch() {
        let source_dir = tempfile::tempdir().expect("source");
        let first = source_dir.path().join("one.flac");
        let second = source_dir.path().join("two.flac");
        std::fs::write(&first, b"one").expect("first");
        std::fs::write(&second, b"two").expect("second");
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Wav);
        let engine = FakeInvoker::new(FakeMode::Fail);

        let (outcomes, _staging, started, finished) = run(
            &engine,
            &convert,
            &[first, second],
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 2);
        assert_eq!(started.load(Ordering::Relaxed), 2);
        assert_eq!(finished.load(Ordering::Relaxed), 2);
        assert!(matches!(outcomes[0], AudioOutcome::Failed { .. }));
        assert!(matches!(outcomes[1], AudioOutcome::Failed { .. }));
        if let AudioOutcome::Failed { error, .. } = &outcomes[0] {
            assert!(error.message.contains("failed on purpose"));
        }
    }

    #[test]
    fn cancellation_reports_pending_files_without_touching_the_engine() {
        let source_dir = tempfile::tempdir().expect("source");
        let first = source_dir.path().join("one.flac");
        let second = source_dir.path().join("two.flac");
        std::fs::write(&first, b"one").expect("first");
        std::fs::write(&second, b"two").expect("second");
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Wav);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, started, finished) = run(
            &engine,
            &convert,
            &[first, second],
            Arc::new(AtomicBool::new(true)),
        );

        assert_eq!(engine.calls(), 0);
        assert_eq!(started.load(Ordering::Relaxed), 0);
        assert_eq!(finished.load(Ordering::Relaxed), 2);
        assert!(matches!(outcomes[0], AudioOutcome::Canceled { .. }));
        assert!(matches!(outcomes[1], AudioOutcome::Canceled { .. }));
    }

    #[test]
    fn unsupported_extension_fails_before_the_engine_runs() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("document.pdf");
        std::fs::write(&source, b"pdf").expect("source");
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Mp3);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            AudioOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::InvalidInput);
                assert!(
                    error
                        .message
                        .contains("not a supported audio conversion input")
                );
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn video_without_an_audio_track_is_rejected() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("silent.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut extract = request(AudioOp::Extract);
        extract.format = Some(AudioFormat::Mp3);
        let engine = FakeInvoker::new(FakeMode::WriteOutput).without_audio();

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &extract,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            AudioOutcome::Failed { error, .. } => {
                assert!(error.message.contains("does not contain an audio track"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn trim_start_beyond_the_file_is_rejected() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("song.flac");
        std::fs::write(&source, b"audio").expect("source");
        let mut trim = request(AudioOp::Trim);
        trim.start_seconds = Some(3.0);
        trim.end_seconds = Some(4.0);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &trim,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            AudioOutcome::Failed { error, .. } => {
                assert!(error.message.contains("beyond the end"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn empty_output_from_the_engine_is_reported_not_published() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("song.flac");
        std::fs::write(&source, b"audio").expect("source");
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Flac);
        let engine = FakeInvoker::new(FakeMode::WriteNothing);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert!(matches!(outcomes[0], AudioOutcome::Failed { .. }));
    }

    #[test]
    fn metadata_plan_keeps_the_source_container_and_copies_streams() {
        let mut metadata = request(AudioOp::Metadata);
        metadata.tags = Some(AudioTags {
            title: Some("Title".into()),
            ..AudioTags::default()
        });
        let (plan, suffix) = plan_for(Path::new("/music/song.m4a"), &metadata).expect("plan");
        assert_eq!(suffix, "");
        assert_eq!(plan.extension, "m4a");
        assert_eq!(plan.format, None);
    }

    #[test]
    fn metadata_write_refuses_non_tag_containers() {
        let metadata = request(AudioOp::Metadata);
        let error = plan_for(Path::new("/music/song.aac"), &metadata).expect_err("aac refused");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("cannot store tags"));
    }

    // ---------- real-engine verification (skipped when absent) ----------

    fn generate_sine(engine: &AudioEngine, path: &Path) {
        let capture = tempfile::tempdir().expect("capture");
        let mut command = hidden_command(engine.ffmpeg_path());
        command
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(path);
        let result = run_command(
            "FFmpeg",
            command,
            Duration::from_secs(60),
            None,
            Some(capture.path()),
        )
        .expect("spawn FFmpeg");
        assert!(
            result.status.success(),
            "sine generation failed: {}",
            result.stderr
        );
    }

    fn generate_test_video(engine: &AudioEngine, path: &Path) {
        let capture = tempfile::tempdir().expect("capture");
        let mut command = hidden_command(engine.ffmpeg_path());
        command
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=2:size=64x64:rate=10",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(path);
        let result = run_command(
            "FFmpeg",
            command,
            Duration::from_secs(60),
            None,
            Some(capture.path()),
        )
        .expect("spawn FFmpeg");
        assert!(
            result.status.success(),
            "test video generation failed: {}",
            result.stderr
        );
    }

    #[test]
    fn real_ffmpeg_round_trip_when_available() {
        let Ok(engine) = AudioEngine::discover() else {
            eprintln!("FFmpeg not installed; skipping real-engine round-trip test");
            return;
        };
        let work = tempfile::tempdir().expect("work");
        let source = work.path().join("source.wav");
        generate_sine(&engine, &source);

        // Convert WAV → FLAC (native codec; portable across FFmpeg builds).
        let staging = work.path().join("staging");
        let (hooks, _, _) = test_hooks();
        let mut convert = request(AudioOp::Convert);
        convert.format = Some(AudioFormat::Flac);
        let outcomes = audio_batch(
            std::slice::from_ref(&source),
            &staging,
            &convert,
            &engine,
            Arc::new(AtomicBool::new(false)),
            hooks,
        );
        let converted = match &outcomes[0] {
            AudioOutcome::Completed {
                output_path,
                format,
                duration_seconds,
                ..
            } => {
                assert_eq!(format, "FLAC");
                let duration = duration_seconds.expect("duration");
                assert!((duration - 2.0).abs() < 0.1, "expected ~2s, got {duration}");
                output_path.clone()
            }
            other => panic!("convert failed: {other:?}"),
        };

        // Trim 0.5s … 1.5s → approximately one second.
        let trim_staging = work.path().join("trim");
        let (hooks, _, _) = test_hooks();
        let mut trim = request(AudioOp::Trim);
        trim.start_seconds = Some(0.5);
        trim.end_seconds = Some(1.5);
        let outcomes = audio_batch(
            std::slice::from_ref(&converted),
            &trim_staging,
            &trim,
            &engine,
            Arc::new(AtomicBool::new(false)),
            hooks,
        );
        match &outcomes[0] {
            AudioOutcome::Completed {
                output_path,
                duration_seconds,
                ..
            } => {
                assert!(output_path.ends_with("source-trimmed.flac"));
                let duration = duration_seconds.expect("trim duration");
                assert!(
                    (duration - 1.0).abs() < 0.2,
                    "expected ~1s after trim, got {duration}"
                );
            }
            other => panic!("trim failed: {other:?}"),
        }

        // Metadata round-trip through ffprobe.
        let tag_staging = work.path().join("tags");
        let (hooks, _, _) = test_hooks();
        let mut metadata = request(AudioOp::Metadata);
        metadata.tags = Some(AudioTags {
            title: Some("OmniTools Round Trip".into()),
            artist: Some("Local Test".into()),
            album: Some("M10".into()),
            album_artist: None,
            year: Some("2026".into()),
            track: Some("1".into()),
            genre: Some("Test".into()),
            comment: None,
        });
        let outcomes = audio_batch(
            std::slice::from_ref(&converted),
            &tag_staging,
            &metadata,
            &engine,
            Arc::new(AtomicBool::new(false)),
            hooks,
        );
        let tagged = match &outcomes[0] {
            AudioOutcome::Completed { output_path, .. } => output_path.clone(),
            other => panic!("metadata write failed: {other:?}"),
        };
        let reports = inspect_metadata(&[tagged.to_string_lossy().into_owned()], &engine);
        let report = &reports[0];
        assert!(report.error.is_none(), "report error: {:?}", report.error);
        assert_eq!(report.tags.title.as_deref(), Some("OmniTools Round Trip"));
        assert_eq!(report.tags.artist.as_deref(), Some("Local Test"));
        assert_eq!(report.tags.album.as_deref(), Some("M10"));
        assert_eq!(report.tags.year.as_deref(), Some("2026"));
        assert_eq!(report.tags.track.as_deref(), Some("1"));

        // Extract the first audio track from a generated MP4 to WAV.
        let video = work.path().join("clip.mp4");
        generate_test_video(&engine, &video);
        let extract_staging = work.path().join("extract");
        let (hooks, _, _) = test_hooks();
        let mut extract = request(AudioOp::Extract);
        extract.format = Some(AudioFormat::Wav);
        let outcomes = audio_batch(
            std::slice::from_ref(&video),
            &extract_staging,
            &extract,
            &engine,
            Arc::new(AtomicBool::new(false)),
            hooks,
        );
        match &outcomes[0] {
            AudioOutcome::Completed {
                output_path,
                format,
                duration_seconds,
                ..
            } => {
                assert_eq!(format, "WAV");
                assert!(output_path.ends_with("clip.wav"));
                let duration = duration_seconds.expect("extract duration");
                assert!(
                    (duration - 2.0).abs() < 0.2,
                    "expected ~2s extracted, got {duration}"
                );
            }
            other => panic!("extract failed: {other:?}"),
        }
    }
}
