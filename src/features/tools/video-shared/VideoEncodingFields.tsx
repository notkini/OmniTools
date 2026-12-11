/**
 * Encoder controls shared by the video converter and compressor. Every option
 * maps to real FFmpeg arguments in `processing/video.rs`; format labels are
 * containers with a fixed codec family (MP4/MKV/MOV → H.264 + AAC, WebM →
 * VP9 + Opus, AVI → MPEG-4 + MP3).
 */
import type { ReactNode } from "react";

export type VideoOutputFormat = "mp4" | "mkv" | "mov" | "webm" | "avi";
export type VideoQuality = "high" | "balanced" | "small";
export type VideoResolution = "original" | "p1080" | "p720" | "p480";

export const VIDEO_OUTPUT_FORMATS: ReadonlyArray<{
  value: VideoOutputFormat;
  label: string;
  codecs: string;
}> = [
  { value: "mp4", label: "MP4", codecs: "H.264 + AAC · most compatible" },
  { value: "mkv", label: "MKV", codecs: "H.264 + AAC · flexible container" },
  { value: "mov", label: "MOV", codecs: "H.264 + AAC · Apple-friendly" },
  { value: "webm", label: "WebM", codecs: "VP9 + Opus · open web format" },
  { value: "avi", label: "AVI", codecs: "MPEG-4 + MP3 · legacy players" },
];

export const VIDEO_QUALITY_OPTIONS: ReadonlyArray<{
  value: VideoQuality;
  label: string;
  hint: string;
}> = [
  { value: "high", label: "High quality", hint: "Larger file, fewer artifacts" },
  { value: "balanced", label: "Balanced", hint: "Good quality at a moderate size" },
  { value: "small", label: "Small file", hint: "Visible compression, smallest output" },
];

export const VIDEO_RESOLUTION_OPTIONS: ReadonlyArray<{
  value: VideoResolution;
  label: string;
}> = [
  { value: "original", label: "Original resolution" },
  { value: "p1080", label: "Cap at 1080p" },
  { value: "p720", label: "Cap at 720p" },
  { value: "p480", label: "Cap at 480p" },
];

export const VIDEO_AUDIO_BITRATES_KBPS: readonly number[] = [
  64, 96, 128, 160, 192, 256, 320,
];

export interface VideoEncodingFieldsProps {
  /** Unique prefix so several instances keep distinct ids. */
  idPrefix: string;
  /** Omit both to hide the container selector (the compressor targets MP4). */
  format?: VideoOutputFormat;
  onFormatChange?: (format: VideoOutputFormat) => void;
  quality: VideoQuality;
  onQualityChange: (quality: VideoQuality) => void;
  resolution: VideoResolution;
  onResolutionChange: (resolution: VideoResolution) => void;
  /** Omit to hide the audio-bitrate selector. */
  audioBitrateKbps?: string;
  onAudioBitrateChange?: (value: string) => void;
}

export function VideoEncodingFields({
  idPrefix,
  format,
  onFormatChange,
  quality,
  onQualityChange,
  resolution,
  onResolutionChange,
  audioBitrateKbps,
  onAudioBitrateChange,
}: VideoEncodingFieldsProps): ReactNode {
  const formatEntry = VIDEO_OUTPUT_FORMATS.find((entry) => entry.value === format);
  return (
    <>
      {format !== undefined && onFormatChange !== undefined ? (
        <div className="option-group">
          <label className="option-label" htmlFor={`${idPrefix}-format`}>
            Output format
          </label>
          <select
            id={`${idPrefix}-format`}
            className="select"
            value={format}
            onChange={(event) =>
              onFormatChange(event.target.value as VideoOutputFormat)
            }
          >
            {VIDEO_OUTPUT_FORMATS.map((entry) => (
              <option key={entry.value} value={entry.value}>
                {entry.label}
              </option>
            ))}
          </select>
          {formatEntry !== undefined ? (
            <span className="option-hint">{formatEntry.codecs}</span>
          ) : null}
        </div>
      ) : null}
      <div className="option-group">
        <label className="option-label" htmlFor={`${idPrefix}-quality`}>
          Quality
        </label>
        <select
          id={`${idPrefix}-quality`}
          className="select"
          value={quality}
          onChange={(event) =>
            onQualityChange(event.target.value as VideoQuality)
          }
        >
          {VIDEO_QUALITY_OPTIONS.map((entry) => (
            <option key={entry.value} value={entry.value}>
              {entry.label}
            </option>
          ))}
        </select>
        <span className="option-hint">
          {VIDEO_QUALITY_OPTIONS.find((entry) => entry.value === quality)?.hint}
        </span>
      </div>
      <div className="option-group">
        <label className="option-label" htmlFor={`${idPrefix}-resolution`}>
          Resolution
        </label>
        <select
          id={`${idPrefix}-resolution`}
          className="select"
          value={resolution}
          onChange={(event) =>
            onResolutionChange(event.target.value as VideoResolution)
          }
        >
          {VIDEO_RESOLUTION_OPTIONS.map((entry) => (
            <option key={entry.value} value={entry.value}>
              {entry.label}
            </option>
          ))}
        </select>
        <span className="option-hint">
          Smaller sources are never upscaled — a cap only shrinks larger videos.
        </span>
      </div>
      {audioBitrateKbps !== undefined &&
      onAudioBitrateChange !== undefined ? (
        <div className="option-group">
          <label className="option-label" htmlFor={`${idPrefix}-audio-bitrate`}>
            Audio bitrate
          </label>
          <select
            id={`${idPrefix}-audio-bitrate`}
            className="select"
            value={audioBitrateKbps}
            onChange={(event) => onAudioBitrateChange(event.target.value)}
          >
            {VIDEO_AUDIO_BITRATES_KBPS.map((kbps) => (
              <option key={kbps} value={String(kbps)}>
                {kbps} kbps
              </option>
            ))}
          </select>
          <span className="option-hint">
            Audio is always re-encoded for the target container: AAC, Opus or
            MP3 depending on the chosen format.
          </span>
        </div>
      ) : null}
    </>
  );
}
