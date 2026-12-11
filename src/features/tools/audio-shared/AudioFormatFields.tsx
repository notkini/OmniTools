/**
 * Output-format controls shared by the audio converter and audio extractor.
 * Real values only: lossless containers hide the bitrate field because FFmpeg
 * ignores it, and every option maps to a codec the backend actually requests.
 */
import type { ReactNode } from "react";

export type AudioOutputFormat = "mp3" | "wav" | "ogg" | "flac" | "m4a";

export const AUDIO_OUTPUT_FORMATS: ReadonlyArray<{
  value: AudioOutputFormat;
  label: string;
  lossy: boolean;
}> = [
  { value: "mp3", label: "MP3", lossy: true },
  { value: "m4a", label: "M4A (AAC)", lossy: true },
  { value: "ogg", label: "OGG (Vorbis)", lossy: true },
  { value: "wav", label: "WAV (lossless)", lossy: false },
  { value: "flac", label: "FLAC (lossless)", lossy: false },
];

export const BITRATE_OPTIONS_KBPS: readonly number[] = [96, 128, 160, 192, 256, 320];

export function isLossyFormat(format: AudioOutputFormat): boolean {
  return AUDIO_OUTPUT_FORMATS.some((entry) => entry.value === format && entry.lossy);
}

export interface AudioFormatFieldsProps {
  /** Unique prefix so two instances on one page keep distinct ids. */
  idPrefix: string;
  format: AudioOutputFormat;
  onFormatChange: (format: AudioOutputFormat) => void;
  bitrateKbps: string;
  onBitrateChange: (value: string) => void;
}

export function AudioFormatFields({
  idPrefix,
  format,
  onFormatChange,
  bitrateKbps,
  onBitrateChange,
}: AudioFormatFieldsProps): ReactNode {
  const lossy = isLossyFormat(format);
  return (
    <>
      <div className="option-group">
        <label className="option-label" htmlFor={`${idPrefix}-format`}>
          Output format
        </label>
        <select
          id={`${idPrefix}-format`}
          className="select"
          value={format}
          onChange={(event) => onFormatChange(event.target.value as AudioOutputFormat)}
        >
          {AUDIO_OUTPUT_FORMATS.map((entry) => (
            <option key={entry.value} value={entry.value}>
              {entry.label}
            </option>
          ))}
        </select>
      </div>
      {lossy ? (
        <div className="option-group">
          <label className="option-label" htmlFor={`${idPrefix}-bitrate`}>
            Bitrate
          </label>
          <select
            id={`${idPrefix}-bitrate`}
            className="select"
            value={bitrateKbps}
            onChange={(event) => onBitrateChange(event.target.value)}
          >
            {BITRATE_OPTIONS_KBPS.map((kbps) => (
              <option key={kbps} value={String(kbps)}>
                {kbps} kbps
              </option>
            ))}
          </select>
          <span className="option-hint">
            Higher bitrates keep more detail and produce larger files.
          </span>
        </div>
      ) : (
        <div className="option-group">
          <span className="option-label">Bitrate</span>
          <span className="option-hint">
            Lossless output ignores bitrate — every sample is preserved.
          </span>
        </div>
      )}
    </>
  );
}
