//! Local video tools (M11) driven by a **system-installed FFmpeg**.
//!
//! Uses the shared engine in `processing/ffmpeg.rs` (runtime discovery,
//! version probes, ffprobe JSON) — FFmpeg is never bundled, downloaded, or a
//! Cargo dependency. Architecture follows `audio.rs`: no Tauri types, staged
//! (temp) outputs, real cancellation and timeouts through
//! [`crate::processing::exec`], sequential execution (FFmpeg already
//! multi-threads internally), and an injectable [`VideoInvoker`] so unit tests
//! never need the real engine.
//!
//! Scope: one tool per job, not one per format pair —
//! [`VideoOp::Convert`], [`VideoOp::Compress`], [`VideoOp::Trim`],
//! [`VideoOp::Gif`], and [`VideoOp::Frames`]. Metadata is a read-only
//! inspection path (`inspect_metadata`), not a re-encode.

use crate::error::{AppError, AppErrorCode};
use crate::paths::validate_read_path;
use crate::processing::exec::{hidden_command, run_command, stderr_tail};
pub use crate::processing::ffmpeg::{FfmpegEngine, VIDEO_INPUT_EXTENSIONS};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Hard bound per file. Video encoding is slower than audio, but a stuck
/// engine must never wedge the app forever.
pub const JOB_TIMEOUT: Duration = Duration::from_secs(60 * 60);

const ERROR_MAX_LINES: usize = 4;
const ERROR_MAX_CHARS: usize = 600;

/// Disk-safety bound: interval extraction refuses plans that would write more
/// frames than this. The UI explains how to raise the interval.
const MAX_INTERVAL_FRAMES: u64 = 2_000;

/// Timestamp mode is bounded for the same reason.
const MAX_TIMESTAMPS: usize = 100;

static STAGED_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

fn next_staged_id() -> String {
    let n = STAGED_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("staged-video-{n}")
}

// ---------- operations and wire model ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoOp {
    Convert,
    Compress,
    Trim,
    Gif,
    Frames,
}

impl VideoOp {
    /// Verb used in FFmpeg failure messages.
    pub fn verb(self) -> &'static str {
        match self {
            Self::Convert => "convert",
            Self::Compress => "compress",
            Self::Trim => "trim",
            Self::Gif => "turn into a GIF",
            Self::Frames => "extract frames from",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Convert => "video conversion",
            Self::Compress => "compression",
            Self::Trim => "trimming",
            Self::Gif => "GIF export",
            Self::Frames => "frame extraction",
        }
    }
}

/// Output containers this module can encode. Every codec is present in
/// ordinary FFmpeg builds; a build without one still fails honestly with
/// FFmpeg's own "unknown encoder" message surfaced in the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoFormat {
    Mp4,
    Mkv,
    Mov,
    Webm,
    Avi,
}

impl VideoFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
            Self::Mov => "mov",
            Self::Webm => "webm",
            Self::Avi => "avi",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mkv => "MKV",
            Self::Mov => "MOV",
            Self::Webm => "WebM",
            Self::Avi => "AVI",
        }
    }

    /// Quality-based video encoder arguments. CRF is honest constant quality:
    /// FFmpeg chooses the bitrate needed to hit it.
    fn video_codec_args(self, quality: VideoQuality) -> Vec<String> {
        match self {
            Self::Mp4 | Self::Mkv | Self::Mov => vec![
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                quality.crf().to_string(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::Webm => vec![
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                quality.crf().to_string(),
                "-b:v".into(),
                "0".into(),
                "-row-mt".into(),
                "1".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ],
            Self::Avi => vec![
                "-c:v".into(),
                "mpeg4".into(),
                "-q:v".into(),
                quality.mpeg4_q().to_string(),
            ],
        }
    }

    fn audio_codec_args(self, bitrate_kbps: u32) -> Vec<String> {
        let codec = match self {
            Self::Mp4 | Self::Mkv | Self::Mov => "aac",
            Self::Webm => "libopus",
            Self::Avi => "libmp3lame",
        };
        vec![
            "-c:a".into(),
            codec.into(),
            "-b:a".into(),
            format!("{bitrate_kbps}k"),
        ]
    }

    fn container_args(self) -> Vec<String> {
        match self {
            Self::Mp4 | Self::Mov => vec!["-movflags".into(), "+faststart".into()],
            Self::Mkv | Self::Webm | Self::Avi => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQuality {
    High,
    Balanced,
    Small,
}

impl VideoQuality {
    fn crf(self) -> u32 {
        match self {
            Self::High => 20,
            Self::Balanced => 23,
            Self::Small => 28,
        }
    }

    fn mpeg4_q(self) -> u32 {
        match self {
            Self::High => 2,
            Self::Balanced => 4,
            Self::Small => 6,
        }
    }
}

/// Caps output height without ever upscaling a smaller source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolutionCap {
    Original,
    P1080,
    P720,
    P480,
}

impl ResolutionCap {
    fn height(self) -> Option<u32> {
        match self {
            Self::Original => None,
            Self::P1080 => Some(1080),
            Self::P720 => Some(720),
            Self::P480 => Some(480),
        }
    }

    fn scale_filter(self) -> Option<String> {
        self.height()
            .map(|height| format!("scale=-2:min(ih\\,{height})"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameMode {
    Interval,
    Timestamps,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameFormat {
    Png,
    Jpeg,
}

impl FrameFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
        }
    }
}

/// One request across IPC — camelCase JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoRequest {
    pub op: VideoOp,
    #[serde(default)]
    pub format: Option<VideoFormat>,
    #[serde(default)]
    pub quality: Option<VideoQuality>,
    #[serde(default)]
    pub resolution: Option<ResolutionCap>,
    #[serde(default)]
    pub audio_bitrate_kbps: Option<u32>,
    #[serde(default)]
    pub start_seconds: Option<f64>,
    #[serde(default)]
    pub end_seconds: Option<f64>,
    #[serde(default)]
    pub gif_fps: Option<u32>,
    /// `None` keeps the source width; a value caps it without upscaling.
    #[serde(default)]
    pub gif_width: Option<u32>,
    #[serde(default)]
    pub frame_mode: Option<FrameMode>,
    #[serde(default)]
    pub frame_interval_seconds: Option<f64>,
    #[serde(default)]
    pub frame_timestamps: Option<Vec<f64>>,
    #[serde(default)]
    pub frame_format: Option<FrameFormat>,
    #[serde(default)]
    pub frame_quality: Option<u32>,
}

impl VideoRequest {
    /// Backend validation — the UI is not trusted to clamp values.
    pub fn validate(&self) -> Result<(), AppError> {
        match self.op {
            VideoOp::Convert => {
                if self.format.is_none() {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "choose an output format for video conversion",
                    ));
                }
            }
            VideoOp::Compress => {}
            VideoOp::Trim | VideoOp::Gif => {
                let start = self.start_seconds.ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "a start time is required")
                })?;
                let end = self.end_seconds.ok_or_else(|| {
                    AppError::new(AppErrorCode::InvalidInput, "an end time is required")
                })?;
                if !start.is_finite() || start < 0.0 {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "the start must be zero or a positive number of seconds",
                    ));
                }
                if !end.is_finite() || end <= start {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "the end must be greater than the start",
                    ));
                }
                if self.op == VideoOp::Gif {
                    if let Some(fps) = self.gif_fps
                        && !(1..=30).contains(&fps)
                    {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            format!("GIF frame rate must be between 1 and 30 fps (got {fps})"),
                        ));
                    }
                    if let Some(width) = self.gif_width
                        && !(16..=1920).contains(&width)
                    {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            format!("GIF width must be between 16 and 1920 px (got {width})"),
                        ));
                    }
                }
            }
            VideoOp::Frames => match self.frame_mode {
                Some(FrameMode::Interval) => {
                    let interval = self.frame_interval_seconds.ok_or_else(|| {
                        AppError::new(AppErrorCode::InvalidInput, "a frame interval is required")
                    })?;
                    if !interval.is_finite() || !(0.1..=3600.0).contains(&interval) {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            "the frame interval must be between 0.1 and 3600 seconds",
                        ));
                    }
                }
                Some(FrameMode::Timestamps) => {
                    let stamps = self.frame_timestamps.as_ref().ok_or_else(|| {
                        AppError::new(
                            AppErrorCode::InvalidInput,
                            "enter at least one timestamp to extract",
                        )
                    })?;
                    if stamps.is_empty() || stamps.len() > MAX_TIMESTAMPS {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            format!("enter between 1 and {MAX_TIMESTAMPS} timestamps per batch"),
                        ));
                    }
                    for stamp in stamps {
                        if !stamp.is_finite() || *stamp < 0.0 {
                            return Err(AppError::new(
                                AppErrorCode::InvalidInput,
                                "timestamps must be zero or positive numbers of seconds",
                            ));
                        }
                    }
                    if stamps.windows(2).any(|pair| pair[1] <= pair[0]) {
                        return Err(AppError::new(
                            AppErrorCode::InvalidInput,
                            "timestamps must be in strictly ascending order",
                        ));
                    }
                }
                None => {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        "choose an interval or timestamp mode for frame extraction",
                    ));
                }
            },
        }

        if let Some(bitrate) = self.audio_bitrate_kbps
            && !(32..=320).contains(&bitrate)
        {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("audio bitrate must be between 32 and 320 kbps (got {bitrate})"),
            ));
        }
        if let Some(quality) = self.frame_quality
            && !(2..=31).contains(&quality)
        {
            return Err(AppError::new(
                AppErrorCode::InvalidInput,
                format!("JPEG quality must be between 2 and 31 (got {quality})"),
            ));
        }
        Ok(())
    }
}

// ---------- probing ----------

#[derive(Debug, Clone)]
pub struct StreamSummary {
    pub index: u32,
    pub kind: String,
    pub codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub language: Option<String>,
}

/// The honest facts ffprobe can report for one video file.
#[derive(Debug, Clone)]
pub struct VideoProbe {
    pub duration_seconds: Option<f64>,
    pub container: Option<String>,
    pub has_video: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub video_codec: Option<String>,
    pub frame_rate: Option<f64>,
    pub audio_codec: Option<String>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub streams: Vec<StreamSummary>,
    /// Lowercased tag keys (format tags plus the first video stream's tags).
    pub tags: BTreeMap<String, String>,
}

/// One engine invocation for a single input. Tests substitute a fake that
/// writes fixture bytes, so batch logic is fully testable without FFmpeg.
pub trait VideoInvoker: Send + Sync {
    fn inspect(&self, path: &Path) -> Result<VideoProbe, AppError>;

    fn process(
        &self,
        input: &Path,
        output: &Path,
        request: &VideoRequest,
        plan: &OutputPlan,
        cancel: &AtomicBool,
    ) -> Result<(), AppError>;

    /// Extracts interval/timestamp frames into `output_dir`, returning the
    /// real number of frames written.
    fn extract_frames(
        &self,
        input: &Path,
        output_dir: &Path,
        stem: &str,
        request: &VideoRequest,
        plan: &OutputPlan,
        cancel: &AtomicBool,
    ) -> Result<u32, AppError>;
}

/// Resolved output plan for one file.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputPlan {
    pub extension: String,
    pub format: Option<VideoFormat>,
    pub quality: VideoQuality,
    pub resolution: ResolutionCap,
    pub audio_bitrate_kbps: Option<u32>,
    pub gif_fps: u32,
    pub gif_width: Option<u32>,
    pub frame_format: FrameFormat,
    pub frame_quality: u32,
}

impl VideoInvoker for FfmpegEngine {
    fn inspect(&self, path: &Path) -> Result<VideoProbe, AppError> {
        let value = self.probe_json(path)?;
        Ok(parse_probe_value(&value))
    }

    fn process(
        &self,
        input: &Path,
        output: &Path,
        request: &VideoRequest,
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

    fn extract_frames(
        &self,
        input: &Path,
        output_dir: &Path,
        stem: &str,
        request: &VideoRequest,
        plan: &OutputPlan,
        cancel: &AtomicBool,
    ) -> Result<u32, AppError> {
        let extension = plan.frame_format.extension();
        match request.frame_mode {
            Some(FrameMode::Interval) => {
                let interval = request.frame_interval_seconds.unwrap_or(1.0);
                let pattern = output_dir.join(format!("{stem}_frame_%05d.{extension}"));
                let filter = format!("fps={}", 1.0 / interval);
                let mut args: Vec<OsString> = common_args();
                args.push("-i".into());
                args.push(input.as_os_str().to_owned());
                args.push("-vf".into());
                args.push(filter.into());
                args.push("-an".into());
                args.push("-sn".into());
                args.push("-dn".into());
                if plan.frame_format == FrameFormat::Jpeg {
                    args.push("-q:v".into());
                    args.push(plan.frame_quality.to_string().into());
                }
                args.push(pattern.as_os_str().to_owned());
                self.run_frame_command(input, args, cancel, request.op)?;
                Ok(count_files(output_dir))
            }
            Some(FrameMode::Timestamps) => {
                let stamps = request.frame_timestamps.clone().unwrap_or_default();
                let mut written = 0u32;
                for (index, stamp) in stamps.iter().enumerate() {
                    if cancel.load(Ordering::Relaxed) {
                        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
                    }
                    let file_name =
                        format!("{stem}_frame_{:04}_at_{stamp:.3}s.{extension}", index + 1);
                    let output = output_dir.join(file_name);
                    let mut args: Vec<OsString> = common_args();
                    args.push("-ss".into());
                    args.push(format!("{stamp}").into());
                    args.push("-i".into());
                    args.push(input.as_os_str().to_owned());
                    args.push("-frames:v".into());
                    args.push("1".into());
                    args.push("-an".into());
                    args.push("-sn".into());
                    args.push("-dn".into());
                    if plan.frame_format == FrameFormat::Jpeg {
                        args.push("-q:v".into());
                        args.push(plan.frame_quality.to_string().into());
                    }
                    args.push(output.as_os_str().to_owned());
                    self.run_frame_command(input, args, cancel, request.op)?;
                    match std::fs::metadata(&output) {
                        Ok(metadata) if metadata.len() > 0 => written += 1,
                        _ => {
                            return Err(AppError::new(
                                AppErrorCode::InvalidInput,
                                format!(
                                    "FFmpeg produced no frame at {stamp:.3}s for {} — the \
                                     timestamp is likely beyond the video's end",
                                    input.display()
                                ),
                            ));
                        }
                    }
                }
                Ok(written)
            }
            None => Err(AppError::new(
                AppErrorCode::InvalidInput,
                "choose an interval or timestamp mode for frame extraction",
            )),
        }
    }
}

impl FfmpegEngine {
    fn run_frame_command(
        &self,
        input: &Path,
        args: Vec<OsString>,
        cancel: &AtomicBool,
        op: VideoOp,
    ) -> Result<(), AppError> {
        let capture_dir = tempfile::tempdir()
            .map_err(|error| AppError::new(AppErrorCode::Io, format!("temp dir: {error}")))?;
        let mut command = hidden_command(self.ffmpeg_path());
        for arg in args {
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
            return Err(ffmpeg_error(input, op, &result.stderr));
        }
        Ok(())
    }
}

fn parse_probe_value(value: &Value) -> VideoProbe {
    let streams = value
        .get("streams")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let video = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("video"));
    let audio = streams
        .iter()
        .find(|stream| stream.get("codec_type").and_then(Value::as_str) == Some("audio"));

    let mut tags = BTreeMap::new();
    if let Some(format_tags) = value
        .get("format")
        .and_then(|format| format.get("tags"))
        .and_then(Value::as_object)
    {
        collect_tags(format_tags, &mut tags, false);
    }
    if let Some(stream_tags) = video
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
            video
                .and_then(|stream| stream.get("duration"))
                .and_then(json_f64)
        })
        .filter(|duration| duration.is_finite() && *duration >= 0.0);

    let bitrate_kbps = value
        .get("format")
        .and_then(|format| format.get("bit_rate"))
        .and_then(json_u64)
        .or_else(|| {
            video
                .and_then(|stream| stream.get("bit_rate"))
                .and_then(json_u64)
        })
        .map(|bps| u32::try_from(bps / 1000).unwrap_or(u32::MAX));

    VideoProbe {
        duration_seconds,
        container: value
            .get("format")
            .and_then(|format| format.get("format_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        has_video: video.is_some(),
        width: video
            .and_then(|stream| stream.get("width"))
            .and_then(json_u32),
        height: video
            .and_then(|stream| stream.get("height"))
            .and_then(json_u32),
        video_codec: video
            .and_then(|stream| stream.get("codec_name"))
            .and_then(Value::as_str)
            .map(str::to_string),
        frame_rate: video
            .and_then(|stream| {
                stream
                    .get("avg_frame_rate")
                    .or_else(|| stream.get("r_frame_rate"))
            })
            .and_then(Value::as_str)
            .and_then(parse_frame_rate),
        audio_codec: audio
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
        streams: streams
            .iter()
            .enumerate()
            .map(|(index, stream)| StreamSummary {
                index: u32::try_from(index).unwrap_or(u32::MAX),
                kind: stream
                    .get("codec_type")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                codec: stream
                    .get("codec_name")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                width: stream.get("width").and_then(json_u32),
                height: stream.get("height").and_then(json_u32),
                frame_rate: stream
                    .get("avg_frame_rate")
                    .or_else(|| stream.get("r_frame_rate"))
                    .and_then(Value::as_str)
                    .and_then(parse_frame_rate),
                sample_rate_hz: stream.get("sample_rate").and_then(json_u32),
                channels: stream.get("channels").and_then(json_u32),
                bitrate_kbps: stream
                    .get("bit_rate")
                    .and_then(json_u64)
                    .map(|bps| u32::try_from(bps / 1000).unwrap_or(u32::MAX)),
                language: stream
                    .get("tags")
                    .and_then(|tags| tags.get("language"))
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })
            .collect(),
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

/// Parses ffprobe's `"30000/1001"` frame-rate fractions; zero/invalid
/// denominators become `None` instead of infinity.
fn parse_frame_rate(raw: &str) -> Option<f64> {
    let (numerator, denominator) = raw.split_once('/')?;
    let numerator: f64 = numerator.parse().ok()?;
    let denominator: f64 = denominator.parse().ok()?;
    if denominator == 0.0 || !numerator.is_finite() || !denominator.is_finite() {
        return None;
    }
    let rate = numerator / denominator;
    (rate.is_finite() && rate > 0.0).then_some(rate)
}

// ---------- FFmpeg arguments ----------

fn common_args() -> Vec<OsString> {
    vec![
        "-hide_banner".into(),
        "-nostdin".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ]
}

fn ffmpeg_args(
    input: &Path,
    output: &Path,
    request: &VideoRequest,
    plan: &OutputPlan,
) -> Vec<OsString> {
    let mut args = common_args();

    // Input-side seeking is decoded forward to the requested timestamp, then
    // `-t` bounds the output. Trim/GIF re-encode for frame-accurate cuts.
    if matches!(request.op, VideoOp::Trim | VideoOp::Gif)
        && let Some(start) = request.start_seconds
    {
        args.push("-ss".into());
        args.push(format!("{start}").into());
    }
    args.push("-i".into());
    args.push(input.as_os_str().to_owned());

    if matches!(request.op, VideoOp::Trim | VideoOp::Gif)
        && let (Some(start), Some(end)) = (request.start_seconds, request.end_seconds)
    {
        args.push("-t".into());
        args.push(format!("{}", end - start).into());
    }

    if request.op == VideoOp::Gif {
        let fps = plan.gif_fps;
        let mut filters: Vec<String> = Vec::new();
        if let Some(width) = plan.gif_width {
            filters.push(format!("scale=min(iw\\,{width}):-2"));
        }
        filters.push(format!("fps={fps}"));
        filters.push(
            "split[s0][s1];[s0]palettegen=max_colors=256[p];[s1][p]paletteuse=dither=sierra2_4a"
                .into(),
        );
        args.push("-vf".into());
        args.push(filters.join(",").into());
        args.push("-an".into());
        args.push("-sn".into());
        args.push("-dn".into());
        args.push("-loop".into());
        args.push("0".into());
    } else {
        args.push("-map".into());
        args.push("0:v:0".into());
        args.push("-map".into());
        args.push("0:a?".into());
        args.push("-sn".into());
        args.push("-dn".into());
        if let Some(filter) = plan.resolution.scale_filter() {
            args.push("-vf".into());
            args.push(filter.into());
        }
        let format = plan.format.unwrap_or(VideoFormat::Mp4);
        for arg in format.video_codec_args(plan.quality) {
            args.push(arg.into());
        }
        for arg in format.audio_codec_args(plan.audio_bitrate_kbps.unwrap_or(128)) {
            args.push(arg.into());
        }
        for arg in format.container_args() {
            args.push(arg.into());
        }
    }

    args.push(output.as_os_str().to_owned());
    args
}

fn ffmpeg_error(input: &Path, op: VideoOp, stderr: &str) -> AppError {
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

/// Keeps the source family for trim; containers FFmpeg cannot write reliably
/// with the chosen codecs become MP4.
fn trim_format(extension: &str) -> VideoFormat {
    match extension {
        "mov" => VideoFormat::Mov,
        "mkv" => VideoFormat::Mkv,
        "webm" | "ogv" => VideoFormat::Webm,
        "avi" => VideoFormat::Avi,
        _ => VideoFormat::Mp4,
    }
}

fn plan_for(path: &Path, request: &VideoRequest) -> Result<(OutputPlan, &'static str), AppError> {
    let extension = extension_of(path);
    let quality = request.quality.unwrap_or(VideoQuality::Balanced);
    let resolution = request.resolution.unwrap_or(ResolutionCap::Original);
    let base = OutputPlan {
        extension: String::new(),
        format: None,
        quality,
        resolution,
        audio_bitrate_kbps: request.audio_bitrate_kbps.or(Some(128)),
        gif_fps: request.gif_fps.unwrap_or(15),
        gif_width: request.gif_width,
        frame_format: request.frame_format.unwrap_or(FrameFormat::Png),
        frame_quality: request.frame_quality.unwrap_or(4),
    };

    match request.op {
        VideoOp::Convert => {
            let format = request.format.ok_or_else(|| {
                AppError::new(
                    AppErrorCode::InvalidInput,
                    "choose an output format for video conversion",
                )
            })?;
            Ok((
                OutputPlan {
                    extension: format.extension().to_string(),
                    format: Some(format),
                    ..base
                },
                "",
            ))
        }
        VideoOp::Compress => Ok((
            OutputPlan {
                extension: VideoFormat::Mp4.extension().to_string(),
                format: Some(VideoFormat::Mp4),
                ..base
            },
            "-compressed",
        )),
        VideoOp::Trim => {
            if extension.is_empty() {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!("{}: the file has no extension to preserve", path.display()),
                ));
            }
            let format = trim_format(&extension);
            Ok((
                OutputPlan {
                    extension: format.extension().to_string(),
                    format: Some(format),
                    resolution: ResolutionCap::Original,
                    ..base
                },
                "-trimmed",
            ))
        }
        VideoOp::Gif => Ok((
            OutputPlan {
                extension: String::from("gif"),
                format: None,
                ..base
            },
            "-gif",
        )),
        VideoOp::Frames => Ok((
            OutputPlan {
                extension: base.frame_format.extension().to_string(),
                format: None,
                ..base
            },
            "_frames",
        )),
    }
}

// ---------- outcome + hooks ----------

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum VideoOutcome {
    #[serde(rename_all = "camelCase")]
    Completed {
        path: PathBuf,
        output_path: PathBuf,
        staged_file_id: String,
        input_size_bytes: u64,
        output_size_bytes: u64,
        format: String,
        /// `None` when ffprobe cannot determine it — never a fabricated zero.
        width: Option<u32>,
        height: Option<u32>,
        duration_seconds: Option<f64>,
        /// Present only for frame bundles; the staged output is a directory.
        frame_count: Option<u32>,
    },
    #[serde(rename_all = "camelCase")]
    Failed { path: PathBuf, error: AppError },
    #[serde(rename_all = "camelCase")]
    Canceled { path: PathBuf },
}

pub type VideoStartedHook = Arc<dyn Fn(usize, &Path) + Send + Sync>;
pub type VideoFinishedHook = Arc<dyn Fn(usize, &Path, &VideoOutcome) + Send + Sync>;

pub struct VideoHooks {
    pub on_started: VideoStartedHook,
    pub on_finished: VideoFinishedHook,
}

// ---------- batch runner ----------

/// Processes every input sequentially. Per-file failures never abort the
/// batch; once cancellation is requested, pending files and the in-flight file
/// become `Canceled`. Completed and failed files keep their state.
pub fn video_batch(
    paths: &[PathBuf],
    output_dir: &Path,
    request: &VideoRequest,
    engine: &dyn VideoInvoker,
    cancel: Arc<AtomicBool>,
    hooks: Arc<VideoHooks>,
) -> Vec<VideoOutcome> {
    if paths.is_empty() {
        return Vec::new();
    }

    if let Err(error) = request.validate() {
        return paths
            .iter()
            .map(|path| VideoOutcome::Failed {
                path: path.clone(),
                error: error.clone(),
            })
            .collect();
    }

    if let Err(error) = std::fs::create_dir_all(output_dir) {
        return paths
            .iter()
            .map(|path| VideoOutcome::Failed {
                path: path.clone(),
                error: AppError::from_io_with_path(&error, output_dir),
            })
            .collect();
    }

    let stems = assign_output_stems(paths);
    let mut outcomes = Vec::with_capacity(paths.len());

    for (index, path) in paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            let outcome = VideoOutcome::Canceled { path: path.clone() };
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
    request: &VideoRequest,
    engine: &dyn VideoInvoker,
    cancel: &AtomicBool,
) -> VideoOutcome {
    match process_one(path, output_dir, stem, request, engine, cancel) {
        Ok(completed) => VideoOutcome::Completed {
            path: path.to_path_buf(),
            output_path: completed.output_path,
            staged_file_id: next_staged_id(),
            input_size_bytes: std::fs::metadata(path)
                .map(|metadata| metadata.len())
                .unwrap_or(0),
            output_size_bytes: completed.output_size_bytes,
            format: completed.format,
            width: completed.width,
            height: completed.height,
            duration_seconds: completed.duration_seconds,
            frame_count: completed.frame_count,
        },
        Err(error) if error.code == AppErrorCode::Canceled || cancel.load(Ordering::Relaxed) => {
            VideoOutcome::Canceled {
                path: path.to_path_buf(),
            }
        }
        Err(error) => VideoOutcome::Failed {
            path: path.to_path_buf(),
            error,
        },
    }
}

struct CompletedOutput {
    output_path: PathBuf,
    output_size_bytes: u64,
    format: String,
    width: Option<u32>,
    height: Option<u32>,
    duration_seconds: Option<f64>,
    frame_count: Option<u32>,
}

fn process_one(
    path: &Path,
    output_dir: &Path,
    stem: &str,
    request: &VideoRequest,
    engine: &dyn VideoInvoker,
    cancel: &AtomicBool,
) -> Result<CompletedOutput, AppError> {
    let extension = extension_of(path);
    if !VIDEO_INPUT_EXTENSIONS.contains(&extension.as_str()) {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!(
                "{}: not a supported {} input — expected: {}",
                path.display(),
                request.op.label(),
                VIDEO_INPUT_EXTENSIONS.join(", ")
            ),
        ));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
    }

    let probe = engine.inspect(path)?;
    if !probe.has_video {
        return Err(AppError::new(
            AppErrorCode::InvalidInput,
            format!("{} does not contain a video track", path.display()),
        ));
    }

    match request.op {
        VideoOp::Trim | VideoOp::Gif => {
            if let (Some(start), Some(duration)) = (request.start_seconds, probe.duration_seconds)
                && start >= duration
            {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!(
                        "{}: start {:.2}s is at or beyond the end of the file ({:.2}s)",
                        path.display(),
                        start,
                        duration
                    ),
                ));
            }
            if request.op == VideoOp::Gif {
                let fps = request.gif_fps.unwrap_or(15) as f64;
                let span =
                    request.end_seconds.unwrap_or(0.0) - request.start_seconds.unwrap_or(0.0);
                if span > 0.0 && span * fps > 10_000.0 {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        format!(
                            "{}: this GIF would need about {} frames — shorten the range or \
                             lower the frame rate",
                            path.display(),
                            (span * fps).round() as u64
                        ),
                    ));
                }
            }
        }
        VideoOp::Frames if request.frame_mode == Some(FrameMode::Interval) => {
            if let Some(duration) = probe.duration_seconds {
                let interval = request.frame_interval_seconds.unwrap_or(1.0);
                let expected = (duration / interval).floor() as u64 + 1;
                if expected > MAX_INTERVAL_FRAMES {
                    return Err(AppError::new(
                        AppErrorCode::InvalidInput,
                        format!(
                            "{}: this interval would extract about {expected} frames — raise \
                             the interval (the limit is {MAX_INTERVAL_FRAMES} per file)",
                            path.display()
                        ),
                    ));
                }
            }
        }
        VideoOp::Frames if request.frame_mode == Some(FrameMode::Timestamps) => {
            if let (Some(duration), Some(stamps)) =
                (probe.duration_seconds, request.frame_timestamps.as_ref())
                && let Some(stamp) = stamps.iter().find(|stamp| **stamp >= duration)
            {
                return Err(AppError::new(
                    AppErrorCode::InvalidInput,
                    format!(
                        "{}: timestamp {:.3}s is at or beyond the end of the file ({:.5}s)",
                        path.display(),
                        stamp,
                        duration
                    ),
                ));
            }
        }
        _ => {}
    }

    let (plan, suffix) = plan_for(path, request)?;

    if request.op == VideoOp::Frames {
        let frame_dir = output_dir.join(format!("{stem}{suffix}"));
        std::fs::create_dir(&frame_dir)
            .map_err(|error| AppError::from_io_with_path(&error, &frame_dir))?;
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        let frame_count =
            match engine.extract_frames(path, &frame_dir, stem, request, &plan, cancel) {
                Ok(count) => count,
                Err(error) => {
                    let _ = std::fs::remove_dir_all(&frame_dir);
                    return Err(error);
                }
            };
        if cancel.load(Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&frame_dir);
            return Err(AppError::new(AppErrorCode::Canceled, "canceled"));
        }
        if frame_count == 0 {
            let _ = std::fs::remove_dir_all(&frame_dir);
            return Err(AppError::new(
                AppErrorCode::Io,
                format!(
                    "FFmpeg reported success but produced no frames for {}",
                    path.display()
                ),
            ));
        }
        let output_size_bytes = directory_size(&frame_dir);
        return Ok(CompletedOutput {
            output_path: frame_dir,
            output_size_bytes,
            format: format!("{} frames", plan.frame_format.label()),
            width: None,
            height: None,
            duration_seconds: probe.duration_seconds,
            frame_count: Some(frame_count),
        });
    }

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

    let output_size_bytes = std::fs::metadata(&output_path)
        .map_err(|error| AppError::from_io_with_path(&error, &output_path))?
        .len();
    if output_size_bytes == 0 {
        let _ = std::fs::remove_file(&output_path);
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "FFmpeg reported success but produced an empty file for {}",
                path.display()
            ),
        ));
    }

    // Trust nothing: the produced file must be readable and carry video.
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
    if !output_info.has_video {
        let _ = std::fs::remove_file(&output_path);
        return Err(AppError::new(
            AppErrorCode::Io,
            format!(
                "FFmpeg finished but produced no video stream for {}",
                path.display()
            ),
        ));
    }

    let format = plan
        .format
        .map(|format| format.label().to_string())
        .unwrap_or_else(|| plan.extension.to_ascii_uppercase());
    Ok(CompletedOutput {
        output_path,
        output_size_bytes,
        format,
        width: output_info.width,
        height: output_info.height,
        duration_seconds: output_info.duration_seconds,
        frame_count: None,
    })
}

fn count_files(dir: &Path) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut count = 0u32;
    for entry in entries.flatten() {
        if entry.path().is_file()
            && std::fs::metadata(entry.path())
                .map(|metadata| metadata.len() > 0)
                .unwrap_or(false)
        {
            count += 1;
        }
    }
    count
}

fn directory_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::metadata(entry.path()).ok())
        .filter(|metadata| metadata.is_file())
        .map(|metadata| metadata.len())
        .sum()
}

// ---------- metadata inspection ----------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoStreamReport {
    pub index: u32,
    pub kind: String,
    pub codec: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub frame_rate: Option<f64>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub bitrate_kbps: Option<u32>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoMetadataEntry {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoMetadataReport {
    pub path: PathBuf,
    pub file_name: String,
    pub file_size_bytes: u64,
    pub container: String,
    pub duration_seconds: Option<f64>,
    pub bitrate_kbps: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub video_codec: Option<String>,
    pub frame_rate: Option<f64>,
    pub audio_codec: Option<String>,
    pub sample_rate_hz: Option<u32>,
    pub channels: Option<u32>,
    pub stream_count: u32,
    pub streams: Vec<VideoStreamReport>,
    pub entries: Vec<VideoMetadataEntry>,
    pub error: Option<AppError>,
}

impl VideoMetadataReport {
    pub(crate) fn failed(path: &Path, error: AppError) -> Self {
        let extension = extension_of(path);
        Self {
            path: path.to_path_buf(),
            file_name: display_name(path),
            file_size_bytes: 0,
            container: if extension.is_empty() {
                String::from("Video")
            } else {
                extension.to_ascii_uppercase()
            },
            duration_seconds: None,
            bitrate_kbps: None,
            width: None,
            height: None,
            video_codec: None,
            frame_rate: None,
            audio_codec: None,
            sample_rate_hz: None,
            channels: None,
            stream_count: 0,
            streams: Vec::new(),
            entries: Vec::new(),
            error: Some(error),
        }
    }
}

/// Reads metadata for every input. Failures are per-file reports, not a batch
/// rejection, so one corrupt file never hides the others.
pub fn inspect_metadata(paths: &[String], engine: &dyn VideoInvoker) -> Vec<VideoMetadataReport> {
    paths
        .iter()
        .map(|raw| {
            let path = PathBuf::from(raw);
            let extension = extension_of(&path);
            if let Err(error) = validate_read_path(&path) {
                return VideoMetadataReport::failed(&path, error);
            }
            let file_size_bytes = std::fs::metadata(&path)
                .map(|metadata| metadata.len())
                .unwrap_or(0);
            let probe = match engine.inspect(&path) {
                Ok(probe) => probe,
                Err(error) => return VideoMetadataReport::failed(&path, error),
            };
            VideoMetadataReport {
                path: path.clone(),
                file_name: display_name(&path),
                file_size_bytes,
                container: if extension.is_empty() {
                    probe
                        .container
                        .as_deref()
                        .map(str::to_ascii_uppercase)
                        .unwrap_or_else(|| String::from("Video"))
                } else {
                    extension.to_ascii_uppercase()
                },
                duration_seconds: probe.duration_seconds,
                bitrate_kbps: probe.bitrate_kbps,
                width: probe.width,
                height: probe.height,
                video_codec: probe.video_codec.clone(),
                frame_rate: probe.frame_rate,
                audio_codec: probe.audio_codec.clone(),
                sample_rate_hz: probe.sample_rate_hz,
                channels: probe.channels,
                stream_count: u32::try_from(probe.streams.len()).unwrap_or(u32::MAX),
                streams: probe
                    .streams
                    .iter()
                    .map(|stream| VideoStreamReport {
                        index: stream.index,
                        kind: stream.kind.clone(),
                        codec: stream.codec.clone(),
                        width: stream.width,
                        height: stream.height,
                        frame_rate: stream.frame_rate,
                        sample_rate_hz: stream.sample_rate_hz,
                        channels: stream.channels,
                        bitrate_kbps: stream.bitrate_kbps,
                        language: stream.language.clone(),
                    })
                    .collect(),
                entries: probe
                    .tags
                    .iter()
                    .map(|(key, value)| VideoMetadataEntry {
                        key: key.clone(),
                        value: value.clone(),
                    })
                    .collect(),
                error: None,
            }
        })
        .collect()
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
/// audio, PDF, and document batch runners.
fn assign_output_stems(paths: &[PathBuf]) -> Vec<String> {
    let mut used: BTreeMap<String, u32> = BTreeMap::new();
    paths
        .iter()
        .map(|path| {
            let raw = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("video");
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
/// device names. Normal video names pass through unchanged.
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
        return String::from("video");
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    fn request(op: VideoOp) -> VideoRequest {
        VideoRequest {
            op,
            format: None,
            quality: None,
            resolution: None,
            audio_bitrate_kbps: None,
            start_seconds: None,
            end_seconds: None,
            gif_fps: None,
            gif_width: None,
            frame_mode: None,
            frame_interval_seconds: None,
            frame_timestamps: None,
            frame_format: None,
            frame_quality: None,
        }
    }

    // ---------- validation ----------

    #[test]
    fn conversion_requires_a_target_format() {
        let error = request(VideoOp::Convert).validate().expect_err("no format");
        assert_eq!(error.code, AppErrorCode::InvalidInput);
        assert!(error.message.contains("choose an output format"));
    }

    #[test]
    fn trim_requires_a_positive_range() {
        let mut trim = request(VideoOp::Trim);
        trim.start_seconds = Some(2.0);
        trim.end_seconds = Some(2.0);
        assert!(trim.validate().is_err());

        trim.end_seconds = Some(3.0);
        assert!(trim.validate().is_ok());

        trim.start_seconds = Some(-1.0);
        assert!(trim.validate().is_err());
    }

    #[test]
    fn gif_frame_rate_and_width_are_bounded() {
        let mut gif = request(VideoOp::Gif);
        gif.start_seconds = Some(0.0);
        gif.end_seconds = Some(1.0);
        gif.gif_fps = Some(0);
        assert!(gif.validate().is_err());

        gif.gif_fps = Some(31);
        assert!(gif.validate().is_err());

        gif.gif_fps = Some(15);
        gif.gif_width = Some(15);
        assert!(gif.validate().is_err());

        gif.gif_width = Some(16);
        assert!(gif.validate().is_ok());
    }

    #[test]
    fn frame_interval_is_bounded_and_required() {
        let mut frames = request(VideoOp::Frames);
        assert!(frames.validate().is_err());

        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(0.05);
        assert!(frames.validate().is_err());

        frames.frame_interval_seconds = Some(0.1);
        assert!(frames.validate().is_ok());
    }

    #[test]
    fn timestamps_must_be_strictly_ascending() {
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Timestamps);
        frames.frame_timestamps = Some(vec![0.5, 0.5]);
        assert!(frames.validate().is_err());

        frames.frame_timestamps = Some(vec![0.5, 0.25]);
        assert!(frames.validate().is_err());

        frames.frame_timestamps = Some(vec![0.0, 0.5, 1.0]);
        assert!(frames.validate().is_ok());
    }

    #[test]
    fn jpeg_quality_is_bounded() {
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(1.0);
        frames.frame_quality = Some(1);
        assert!(frames.validate().is_err());

        frames.frame_quality = Some(2);
        assert!(frames.validate().is_ok());
    }

    // ---------- argument construction ----------

    fn args_for(source: &str, request: &VideoRequest) -> Vec<String> {
        let path = Path::new(source);
        let (plan, _) = plan_for(path, request).expect("plan");
        ffmpeg_args(path, Path::new("out.tmp"), request, &plan)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn mp4_conversion_uses_h264_aac_and_faststart() {
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        let args = args_for("clip.mov", &convert);
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "libx264"]));
        assert!(args.windows(2).any(|pair| pair == ["-c:a", "aac"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-movflags", "+faststart"])
        );
    }

    #[test]
    fn webm_conversion_uses_vp9_and_opus() {
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Webm);
        let args = args_for("clip.mp4", &convert);
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "libvpx-vp9"]));
        assert!(args.windows(2).any(|pair| pair == ["-c:a", "libopus"]));
    }

    #[test]
    fn avi_conversion_uses_mpeg4_and_mp3() {
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Avi);
        let args = args_for("clip.mp4", &convert);
        assert!(args.windows(2).any(|pair| pair == ["-c:v", "mpeg4"]));
        assert!(args.windows(2).any(|pair| pair == ["-c:a", "libmp3lame"]));
    }

    #[test]
    fn resolution_caps_never_upscale() {
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        convert.resolution = Some(ResolutionCap::P720);
        let args = args_for("clip.mkv", &convert);
        assert!(args.iter().any(|arg| arg == "scale=-2:min(ih\\,720)"));
    }

    #[test]
    fn trim_seeks_before_the_input_and_bounds_the_output() {
        let mut trim = request(VideoOp::Trim);
        trim.start_seconds = Some(1.25);
        trim.end_seconds = Some(3.75);
        let args = args_for("clip.mp4", &trim);
        let input_index = args.iter().position(|arg| arg == "-i").expect("-i");
        let seek_index = args.iter().position(|arg| arg == "-ss").expect("-ss");
        assert!(seek_index < input_index);
        assert_eq!(args[seek_index + 1], "1.25");
        let duration_index = args.iter().position(|arg| arg == "-t").expect("-t");
        assert!(duration_index > input_index);
        assert_eq!(args[duration_index + 1], "2.5");
    }

    #[test]
    fn gif_arguments_generate_a_palette_at_the_requested_fps() {
        let mut gif = request(VideoOp::Gif);
        gif.start_seconds = Some(0.0);
        gif.end_seconds = Some(2.0);
        gif.gif_fps = Some(12);
        gif.gif_width = Some(320);
        let args = args_for("clip.mp4", &gif);
        let filter_index = args.iter().position(|arg| arg == "-vf").expect("-vf");
        let filter = &args[filter_index + 1];
        assert!(filter.contains("fps=12"));
        assert!(filter.contains("scale=min(iw\\,320):-2"));
        assert!(filter.contains("palettegen"));
        assert!(filter.contains("paletteuse"));
        assert!(args.windows(2).any(|pair| pair == ["-loop", "0"]));
        assert!(args.iter().any(|arg| arg == "-an"));
    }

    #[test]
    fn interval_frame_arguments_sample_at_the_inverse_interval() {
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(0.5);
        let (plan, suffix) = plan_for(Path::new("clip.mp4"), &frames).expect("plan");
        assert_eq!(suffix, "_frames");
        let mut args: Vec<OsString> = common_args();
        args.push("-vf".into());
        args.push(format!("fps={}", 1.0 / 0.5).into());
        assert_eq!(plan.frame_format, FrameFormat::Png);
        assert_eq!(plan.extension, "png");
        assert_eq!(args.last().unwrap(), "fps=2");
    }

    // ---------- planning + naming ----------

    #[test]
    fn compression_always_targets_mp4_with_a_suffix() {
        let (plan, suffix) =
            plan_for(Path::new("clip.webm"), &request(VideoOp::Compress)).expect("plan");
        assert_eq!(suffix, "-compressed");
        assert_eq!(plan.extension, "mp4");
        assert_eq!(plan.format, Some(VideoFormat::Mp4));
    }

    #[test]
    fn trim_preserves_the_source_family() {
        let cases = [
            ("clip.mov", "mov", VideoFormat::Mov),
            ("clip.mkv", "mkv", VideoFormat::Mkv),
            ("clip.webm", "webm", VideoFormat::Webm),
            ("clip.ogv", "webm", VideoFormat::Webm),
            ("clip.avi", "avi", VideoFormat::Avi),
            ("clip.mp4", "mp4", VideoFormat::Mp4),
            ("clip.wmv", "mp4", VideoFormat::Mp4),
        ];
        for (source, extension, format) in cases {
            let (plan, suffix) =
                plan_for(Path::new(source), &request(VideoOp::Trim)).expect("plan");
            assert_eq!(suffix, "-trimmed", "{source}");
            assert_eq!(plan.extension, extension, "{source}");
            assert_eq!(plan.format, Some(format), "{source}");
        }
    }

    #[test]
    fn gif_and_frame_plans_use_their_own_extensions() {
        let mut gif = request(VideoOp::Gif);
        gif.start_seconds = Some(0.0);
        gif.end_seconds = Some(1.0);
        let (plan, suffix) = plan_for(Path::new("clip.mp4"), &gif).expect("plan");
        assert_eq!(suffix, "-gif");
        assert_eq!(plan.extension, "gif");

        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Timestamps);
        frames.frame_timestamps = Some(vec![0.0]);
        frames.frame_format = Some(FrameFormat::Jpeg);
        let (plan, suffix) = plan_for(Path::new("clip.mp4"), &frames).expect("plan");
        assert_eq!(suffix, "_frames");
        assert_eq!(plan.extension, "jpg");
        assert_eq!(plan.frame_quality, 4);
    }

    #[test]
    fn output_stems_are_unique_case_insensitively() {
        let paths = [
            PathBuf::from("/videos/Clip.mp4"),
            PathBuf::from("/other/clip.mkv"),
            PathBuf::from("/third/CLIP.avi"),
        ];
        let stems = assign_output_stems(&paths);
        assert_eq!(stems, vec!["Clip", "clip_1", "CLIP_2"]);
    }

    #[test]
    fn sanitize_stem_neutralizes_illegal_and_reserved_names() {
        assert_eq!(
            sanitize_stem("a<b>c:d\"e/f\\g|h?i*j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_stem("CON"), "_CON");
        assert_eq!(sanitize_stem("   "), "video");
        assert_eq!(sanitize_stem("normal-name"), "normal-name");
    }

    // ---------- probe parsing ----------

    #[test]
    fn probe_json_reads_video_streams_and_format_facts() {
        let raw = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1920,
                    "height": 1080,
                    "avg_frame_rate": "30000/1001",
                    "bit_rate": "5000000",
                    "tags": {"language": "eng"}
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac",
                    "sample_rate": "48000",
                    "channels": 2
                }
            ],
            "format": {
                "format_name": "mov,mp4,m4a",
                "duration": "12.5",
                "bit_rate": "5200000",
                "tags": {"title": "Clip"}
            }
        }"#;
        let value: Value = serde_json::from_str(raw).expect("json");
        let probe = parse_probe_value(&value);
        assert!(probe.has_video);
        assert_eq!(probe.width, Some(1920));
        assert_eq!(probe.height, Some(1080));
        assert_eq!(probe.video_codec.as_deref(), Some("h264"));
        assert_eq!(probe.container.as_deref(), Some("mov,mp4,m4a"));
        assert_eq!(probe.duration_seconds, Some(12.5));
        assert_eq!(probe.bitrate_kbps, Some(5200));
        let rate = probe.frame_rate.expect("frame rate");
        assert!((rate - 29.97).abs() < 0.001);
        assert_eq!(probe.audio_codec.as_deref(), Some("aac"));
        assert_eq!(probe.sample_rate_hz, Some(48_000));
        assert_eq!(probe.channels, Some(2));
        assert_eq!(probe.streams.len(), 2);
        assert_eq!(probe.streams[0].language.as_deref(), Some("eng"));
        assert_eq!(probe.tags.get("title").map(String::as_str), Some("Clip"));
    }

    #[test]
    fn probe_json_marks_audio_only_files_as_having_no_video() {
        let raw = r#"{
            "streams": [{"codec_type": "audio", "codec_name": "mp3"}],
            "format": {"duration": "3.0"}
        }"#;
        let value: Value = serde_json::from_str(raw).expect("json");
        let probe = parse_probe_value(&value);
        assert!(!probe.has_video);
        assert_eq!(probe.width, None);
    }

    #[test]
    fn zero_denominator_frame_rates_are_ignored() {
        assert_eq!(parse_frame_rate("0/0"), None);
        assert_eq!(
            parse_frame_rate("30000/1001").map(|rate| rate.round()),
            Some(30.0)
        );
    }

    // ---------- fake engine for batch tests ----------

    enum FakeMode {
        WriteOutput,
        WriteFrames,
        WriteNothing,
        Fail,
    }

    struct FakeInvoker {
        mode: FakeMode,
        inputs_have_video: bool,
        duration_seconds: f64,
        calls: AtomicUsize,
        outputs: Mutex<HashSet<PathBuf>>,
        plans: Mutex<Vec<OutputPlan>>,
    }

    impl FakeInvoker {
        fn new(mode: FakeMode) -> Self {
            Self {
                mode,
                inputs_have_video: true,
                duration_seconds: 2.0,
                calls: AtomicUsize::new(0),
                outputs: Mutex::new(HashSet::new()),
                plans: Mutex::new(Vec::new()),
            }
        }

        fn without_video(mut self) -> Self {
            self.inputs_have_video = false;
            self
        }

        fn with_duration(mut self, duration_seconds: f64) -> Self {
            self.duration_seconds = duration_seconds;
            self
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    impl VideoInvoker for FakeInvoker {
        fn inspect(&self, path: &Path) -> Result<VideoProbe, AppError> {
            let outputs = self.outputs.lock().unwrap();
            let is_output = outputs.contains(path);
            Ok(VideoProbe {
                duration_seconds: Some(if is_output {
                    1.0
                } else {
                    self.duration_seconds
                }),
                container: Some(String::from("mov,mp4")),
                has_video: self.inputs_have_video || is_output,
                width: Some(320),
                height: Some(240),
                video_codec: Some(String::from("h264")),
                frame_rate: Some(30.0),
                audio_codec: Some(String::from("aac")),
                sample_rate_hz: Some(48_000),
                channels: Some(2),
                bitrate_kbps: Some(500),
                streams: vec![StreamSummary {
                    index: 0,
                    kind: String::from("video"),
                    codec: Some(String::from("h264")),
                    width: Some(320),
                    height: Some(240),
                    frame_rate: Some(30.0),
                    sample_rate_hz: None,
                    channels: None,
                    bitrate_kbps: Some(500),
                    language: None,
                }],
                tags: BTreeMap::new(),
            })
        }

        fn process(
            &self,
            _input: &Path,
            output: &Path,
            _request: &VideoRequest,
            plan: &OutputPlan,
            _cancel: &AtomicBool,
        ) -> Result<(), AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.plans.lock().unwrap().push(plan.clone());
            match self.mode {
                FakeMode::WriteOutput => {
                    std::fs::write(output, b"fake-video").expect("write fake output");
                    self.outputs.lock().unwrap().insert(output.to_path_buf());
                    Ok(())
                }
                FakeMode::WriteNothing | FakeMode::WriteFrames => Ok(()),
                FakeMode::Fail => Err(AppError::new(
                    AppErrorCode::Io,
                    "the fake engine failed on purpose",
                )),
            }
        }

        fn extract_frames(
            &self,
            _input: &Path,
            output_dir: &Path,
            stem: &str,
            _request: &VideoRequest,
            plan: &OutputPlan,
            _cancel: &AtomicBool,
        ) -> Result<u32, AppError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.plans.lock().unwrap().push(plan.clone());
            match self.mode {
                FakeMode::WriteFrames => {
                    for index in 1..=3 {
                        let path = output_dir.join(format!(
                            "{stem}_frame_{index:05}.{}",
                            plan.frame_format.extension()
                        ));
                        std::fs::write(path, b"fake-frame").expect("write fake frame");
                    }
                    Ok(3)
                }
                FakeMode::Fail => Err(AppError::new(
                    AppErrorCode::Io,
                    "the fake frame extractor failed on purpose",
                )),
                _ => Ok(0),
            }
        }
    }

    fn test_hooks() -> (Arc<VideoHooks>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let started_clone = Arc::clone(&started);
        let finished_clone = Arc::clone(&finished);
        (
            Arc::new(VideoHooks {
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
        engine: &dyn VideoInvoker,
        request: &VideoRequest,
        paths: &[PathBuf],
        cancel: Arc<AtomicBool>,
    ) -> (
        Vec<VideoOutcome>,
        tempfile::TempDir,
        Arc<AtomicUsize>,
        Arc<AtomicUsize>,
    ) {
        let staging = tempfile::tempdir().expect("staging");
        let (hooks, started, finished) = test_hooks();
        let outcomes = video_batch(paths, staging.path(), request, engine, cancel, hooks);
        (outcomes, staging, started, finished)
    }

    #[test]
    fn completed_outcome_reports_real_sizes_dimensions_and_duration() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("Clip.MP4");
        std::fs::write(&source, b"source-bytes").expect("source");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mkv);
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
            VideoOutcome::Completed {
                path,
                output_path,
                staged_file_id,
                input_size_bytes,
                output_size_bytes,
                format,
                width,
                height,
                duration_seconds,
                frame_count,
            } => {
                assert_eq!(path, &source);
                assert!(output_path.starts_with(staging.path()));
                assert!(output_path.ends_with("Clip.mkv"));
                assert!(!staged_file_id.is_empty());
                assert_eq!(*input_size_bytes, 12);
                assert_eq!(*output_size_bytes, 10);
                assert_eq!(format, "MKV");
                assert_eq!(*width, Some(320));
                assert_eq!(*height, Some(240));
                assert_eq!(*duration_seconds, Some(1.0));
                assert_eq!(*frame_count, None);
            }
            other => panic!("expected completed, got {other:?}"),
        }
    }

    #[test]
    fn frame_bundles_report_their_real_frame_count() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(1.0);
        let engine = FakeInvoker::new(FakeMode::WriteFrames);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &frames,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                format,
                frame_count,
                output_size_bytes,
                ..
            } => {
                assert!(output_path.ends_with("clip_frames"));
                assert!(output_path.is_dir());
                assert_eq!(format, "PNG frames");
                assert_eq!(*frame_count, Some(3));
                assert_eq!(*output_size_bytes, 30);
            }
            other => panic!("expected completed frames, got {other:?}"),
        }
    }

    #[test]
    fn failures_do_not_stop_the_rest_of_the_batch() {
        let source_dir = tempfile::tempdir().expect("source");
        let first = source_dir.path().join("one.mp4");
        let second = source_dir.path().join("two.mp4");
        std::fs::write(&first, b"one").expect("first");
        std::fs::write(&second, b"two").expect("second");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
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
        assert!(matches!(outcomes[0], VideoOutcome::Failed { .. }));
        assert!(matches!(outcomes[1], VideoOutcome::Failed { .. }));
        if let VideoOutcome::Failed { error, .. } = &outcomes[0] {
            assert!(error.message.contains("failed on purpose"));
        }
    }

    #[test]
    fn cancellation_reports_pending_files_without_touching_the_engine() {
        let source_dir = tempfile::tempdir().expect("source");
        let first = source_dir.path().join("one.mp4");
        let second = source_dir.path().join("two.mp4");
        std::fs::write(&first, b"one").expect("first");
        std::fs::write(&second, b"two").expect("second");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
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
        assert!(matches!(outcomes[0], VideoOutcome::Canceled { .. }));
        assert!(matches!(outcomes[1], VideoOutcome::Canceled { .. }));
    }

    #[test]
    fn unsupported_extension_fails_before_the_engine_runs() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("document.pdf");
        std::fs::write(&source, b"pdf").expect("source");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            VideoOutcome::Failed { error, .. } => {
                assert_eq!(error.code, AppErrorCode::InvalidInput);
                assert!(
                    error
                        .message
                        .contains("not a supported video conversion input")
                );
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn audio_only_inputs_are_rejected_as_video() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("song.mp3");
        std::fs::write(&source, b"audio").expect("source");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        assert!(matches!(outcomes[0], VideoOutcome::Failed { .. }));
    }

    #[test]
    fn trim_start_beyond_the_file_is_rejected() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut trim = request(VideoOp::Trim);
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
            VideoOutcome::Failed { error, .. } => {
                assert!(error.message.contains("at or beyond the end"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn oversized_gif_requests_are_rejected_before_encoding() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut gif = request(VideoOp::Gif);
        gif.start_seconds = Some(0.0);
        gif.end_seconds = Some(20_000.0);
        gif.gif_fps = Some(1);
        let engine = FakeInvoker::new(FakeMode::WriteOutput);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &gif,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            VideoOutcome::Failed { error, .. } => {
                assert!(error.message.contains("frames"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn oversized_frame_plans_are_rejected_before_extraction() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(0.1);
        let engine = FakeInvoker::new(FakeMode::WriteFrames).with_duration(1000.0);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &frames,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            VideoOutcome::Failed { error, .. } => {
                assert!(error.message.contains("raise"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn timestamps_beyond_the_file_are_rejected_per_file() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Timestamps);
        frames.frame_timestamps = Some(vec![0.5, 2.5]);
        let engine = FakeInvoker::new(FakeMode::WriteFrames);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &frames,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            VideoOutcome::Failed { error, .. } => {
                assert!(error.message.contains("2.500s"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn empty_output_from_the_engine_is_reported_not_published() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        let engine = FakeInvoker::new(FakeMode::WriteNothing);

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert!(matches!(outcomes[0], VideoOutcome::Failed { .. }));
    }

    #[test]
    fn files_without_a_video_track_are_rejected() {
        let source_dir = tempfile::tempdir().expect("source");
        let source = source_dir.path().join("clip.mp4");
        std::fs::write(&source, b"video").expect("source");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mp4);
        let engine = FakeInvoker::new(FakeMode::WriteOutput).without_video();

        let (outcomes, _staging, _started, _finished) = run(
            &engine,
            &convert,
            std::slice::from_ref(&source),
            Arc::new(AtomicBool::new(false)),
        );

        assert_eq!(engine.calls(), 0);
        match &outcomes[0] {
            VideoOutcome::Failed { error, .. } => {
                assert!(error.message.contains("does not contain a video track"));
            }
            other => panic!("expected failed, got {other:?}"),
        }
    }

    #[test]
    fn metadata_reports_every_file() {
        let engine = FakeInvoker::new(FakeMode::WriteOutput);
        let reports = inspect_metadata(
            &[
                String::from("C:/videos/clip.mp4"),
                String::from("C:/videos/broken.mp4"),
            ],
            &engine,
        );
        // The fake engine succeeds for both; the metadata path is per-file.
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].file_name, "clip.mp4");
        assert!(reports[0].error.is_none());
        assert_eq!(reports[0].width, Some(320));
    }

    // ---------- real-engine verification (skipped when absent) ----------

    fn generate_test_video(engine: &FfmpegEngine, path: &Path) {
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
                "testsrc=duration=2:size=160x120:rate=15",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(path);
        let result = run_command(
            "FFmpeg",
            command,
            Duration::from_secs(120),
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

    fn batch(
        engine: &FfmpegEngine,
        request: &VideoRequest,
        input: &Path,
        output_dir: &Path,
    ) -> Vec<VideoOutcome> {
        let (hooks, _, _) = test_hooks();
        video_batch(
            std::slice::from_ref(&input.to_path_buf()),
            output_dir,
            request,
            engine,
            Arc::new(AtomicBool::new(false)),
            hooks,
        )
    }

    #[test]
    fn real_ffmpeg_round_trip_when_available() {
        let Ok(engine) = FfmpegEngine::discover() else {
            eprintln!("FFmpeg not installed; skipping real-engine video round-trip test");
            return;
        };
        let work = tempfile::tempdir().expect("work");
        let source = work.path().join("source.mp4");
        generate_test_video(&engine, &source);

        // Convert MP4 → MKV, capping at 720p (never upscale a 120p source).
        let convert_staging = work.path().join("convert");
        let mut convert = request(VideoOp::Convert);
        convert.format = Some(VideoFormat::Mkv);
        convert.resolution = Some(ResolutionCap::P720);
        let outcomes = batch(&engine, &convert, &source, &convert_staging);
        let converted = match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                format,
                width,
                height,
                duration_seconds,
                ..
            } => {
                assert_eq!(format, "MKV");
                assert_eq!(*width, Some(160));
                assert_eq!(*height, Some(120));
                let duration = duration_seconds.expect("converted duration");
                assert!((duration - 2.0).abs() < 0.2, "expected ~2s, got {duration}");
                output_path.clone()
            }
            other => panic!("convert failed: {other:?}"),
        };

        // Compress to MP4 at the smallest preset.
        let compress_staging = work.path().join("compress");
        let mut compress = request(VideoOp::Compress);
        compress.quality = Some(VideoQuality::Small);
        compress.resolution = Some(ResolutionCap::P480);
        let outcomes = batch(&engine, &compress, &converted, &compress_staging);
        let compressed = match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                format,
                duration_seconds,
                ..
            } => {
                assert_eq!(format, "MP4");
                assert!(output_path.ends_with("source-compressed.mp4"));
                assert!(duration_seconds.expect("compressed duration") > 1.0);
                output_path.clone()
            }
            other => panic!("compress failed: {other:?}"),
        };

        // Trim 0.5s … 1.5s.
        let trim_staging = work.path().join("trim");
        let mut trim = request(VideoOp::Trim);
        trim.start_seconds = Some(0.5);
        trim.end_seconds = Some(1.5);
        let outcomes = batch(&engine, &trim, &compressed, &trim_staging);
        match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                duration_seconds,
                ..
            } => {
                assert!(output_path.ends_with("source-compressed-trimmed.mp4"));
                let duration = duration_seconds.expect("trim duration");
                assert!(
                    (duration - 1.0).abs() < 0.3,
                    "expected ~1s after trim, got {duration}"
                );
            }
            other => panic!("trim failed: {other:?}"),
        }

        // GIF from a sub-second range, capped at 96px wide.
        let gif_staging = work.path().join("gif");
        let mut gif = request(VideoOp::Gif);
        gif.start_seconds = Some(0.2);
        gif.end_seconds = Some(1.2);
        gif.gif_fps = Some(8);
        gif.gif_width = Some(96);
        let outcomes = batch(&engine, &gif, &compressed, &gif_staging);
        let gif_path = match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                frame_count,
                ..
            } => {
                assert!(output_path.ends_with("source-compressed-gif.gif"));
                assert_eq!(*frame_count, None);
                output_path.clone()
            }
            other => panic!("gif failed: {other:?}"),
        };
        let gif_probe = engine.inspect(&gif_path).expect("gif probe");
        assert!(gif_probe.has_video);
        assert_eq!(gif_probe.width, Some(96));

        // Interval frames: 0.5s over ~2s → several PNGs in a folder.
        let frames_staging = work.path().join("frames");
        let mut frames = request(VideoOp::Frames);
        frames.frame_mode = Some(FrameMode::Interval);
        frames.frame_interval_seconds = Some(0.5);
        let outcomes = batch(&engine, &frames, &compressed, &frames_staging);
        match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                frame_count,
                format,
                ..
            } => {
                assert!(output_path.is_dir());
                assert_eq!(format, "PNG frames");
                let count = frame_count.expect("frame count");
                assert!((3..=6).contains(&count), "unexpected frame count {count}");
                let files = std::fs::read_dir(output_path).expect("read frames").count();
                assert_eq!(files as u32, count);
            }
            other => panic!("interval frames failed: {other:?}"),
        }

        // Timestamp frames: exactly one file per requested timestamp.
        let timestamp_staging = work.path().join("timestamps");
        let mut timestamped = request(VideoOp::Frames);
        timestamped.frame_mode = Some(FrameMode::Timestamps);
        timestamped.frame_timestamps = Some(vec![0.1, 1.0]);
        timestamped.frame_format = Some(FrameFormat::Jpeg);
        let outcomes = batch(&engine, &timestamped, &compressed, &timestamp_staging);
        match &outcomes[0] {
            VideoOutcome::Completed {
                output_path,
                frame_count,
                format,
                ..
            } => {
                assert_eq!(format, "JPEG frames");
                assert_eq!(*frame_count, Some(2));
                let files = std::fs::read_dir(output_path).expect("read frames").count();
                assert_eq!(files, 2);
            }
            other => panic!("timestamp frames failed: {other:?}"),
        }

        // Metadata through ffprobe.
        let reports = inspect_metadata(&[source.to_string_lossy().into_owned()], &engine);
        let report = &reports[0];
        assert!(report.error.is_none(), "report error: {:?}", report.error);
        assert_eq!(report.width, Some(160));
        assert_eq!(report.height, Some(120));
        assert_eq!(report.video_codec.as_deref(), Some("h264"));
        assert_eq!(report.audio_codec.as_deref(), Some("aac"));
        assert!(report.stream_count >= 2);
        assert!(report.duration_seconds.expect("duration") > 1.0);
    }
}
