import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  VideoBatchTool,
  VIDEO_EXTENSIONS,
  createVideoStore,
} from "../video-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createVideoStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetVideoFramesStoreForTests(): void {
  store = null;
}

type FrameMode = "interval" | "timestamps";
type FrameFormat = "png" | "jpeg";

const FRAME_QUALITY_OPTIONS: ReadonlyArray<{ value: string; label: string }> = [
  { value: "2", label: "2 — best quality" },
  { value: "4", label: "4 — balanced (default)" },
  { value: "6", label: "6 — smaller" },
  { value: "8", label: "8 — small" },
  { value: "10", label: "10 — smallest" },
];

function parseTimestamps(raw: string): number[] | string {
  const tokens = raw.split(/[\s,;]+/).filter((token) => token !== "");
  if (tokens.length === 0) {
    return "Enter at least one timestamp in seconds.";
  }
  if (tokens.length > 100) {
    return "Enter at most 100 timestamps per batch.";
  }
  const stamps: number[] = [];
  for (const token of tokens) {
    const value = Number(token);
    if (!Number.isFinite(value) || value < 0) {
      return `"${token}" is not a valid timestamp — use seconds, e.g. 0.5 or 12.`;
    }
    stamps.push(value);
  }
  for (let index = 1; index < stamps.length; index += 1) {
    const previous = stamps[index - 1];
    const current = stamps[index];
    if (previous === undefined || current === undefined || current <= previous) {
      return "Timestamps must be strictly ascending (each one greater than the previous).";
    }
  }
  return stamps;
}

export default function VideoFramesPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [mode, setMode] = useState<FrameMode>("interval");
  const [intervalSeconds, setIntervalSeconds] = useState("1");
  const [timestamps, setTimestamps] = useState("0");
  const [format, setFormat] = useState<FrameFormat>("png");
  const [quality, setQuality] = useState("4");

  const buildArgs = useCallback(() => {
    const common = {
      op: "frames",
      frameFormat: format,
      ...(format === "jpeg" ? { frameQuality: Number(quality) } : {}),
    };
    if (mode === "interval") {
      const interval = Number(intervalSeconds);
      if (
        intervalSeconds.trim() === "" ||
        !Number.isFinite(interval) ||
        interval < 0.1 ||
        interval > 3600
      ) {
        return "The frame interval must be between 0.1 and 3600 seconds.";
      }
      return {
        request: {
          ...common,
          frameMode: "interval",
          frameIntervalSeconds: interval,
        },
      };
    }
    const stamps = parseTimestamps(timestamps);
    if (typeof stamps === "string") return stamps;
    return {
      request: {
        ...common,
        frameMode: "timestamps",
        frameTimestamps: stamps,
      },
    };
  }, [format, intervalSeconds, mode, quality, timestamps]);

  return (
    <VideoBatchTool
      store={queueStore}
      dropLabel="Add videos to extract frames from"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Extracted"
      actionName="Extract frames"
      actionProgressLabel="Extracting frames…"
      buildArgs={buildArgs}
      options={
        <>
          <div className="option-group">
            <label className="option-label" htmlFor="video-frames-mode">
              Extraction mode
            </label>
            <select
              id="video-frames-mode"
              className="select"
              value={mode}
              onChange={(event) => setMode(event.target.value as FrameMode)}
            >
              <option value="interval">Every N seconds</option>
              <option value="timestamps">Specific timestamps</option>
            </select>
          </div>
          {mode === "interval" ? (
            <div className="option-group">
              <label className="option-label" htmlFor="video-frames-interval">
                Interval (seconds)
              </label>
              <input
                id="video-frames-interval"
                className="input"
                type="number"
                min={0.1}
                max={3600}
                step={0.1}
                value={intervalSeconds}
                onChange={(event) => setIntervalSeconds(event.target.value)}
              />
              <span className="option-hint">
                Between 0.1 and 3600 seconds. A plan that would extract more
                than 2,000 frames from one file is refused — raise the interval.
              </span>
            </div>
          ) : (
            <div className="option-group">
              <label className="option-label" htmlFor="video-frames-timestamps">
                Timestamps (seconds)
              </label>
              <input
                id="video-frames-timestamps"
                className="input"
                type="text"
                value={timestamps}
                onChange={(event) => setTimestamps(event.target.value)}
                placeholder="e.g. 0.5, 2, 6.25"
              />
              <span className="option-hint">
                Separate timestamps with commas or spaces. They must be strictly
                ascending, up to 100 per batch. A timestamp at or beyond a
                file&apos;s end is reported per file.
              </span>
            </div>
          )}
          <div className="option-group">
            <label className="option-label" htmlFor="video-frames-format">
              Image format
            </label>
            <select
              id="video-frames-format"
              className="select"
              value={format}
              onChange={(event) => setFormat(event.target.value as FrameFormat)}
            >
              <option value="png">PNG — lossless</option>
              <option value="jpeg">JPEG — smaller files</option>
            </select>
          </div>
          {format === "jpeg" ? (
            <div className="option-group">
              <label className="option-label" htmlFor="video-frames-quality">
                JPEG quality
              </label>
              <select
                id="video-frames-quality"
                className="select"
                value={quality}
                onChange={(event) => setQuality(event.target.value)}
              >
                {FRAME_QUALITY_OPTIONS.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
              <span className="option-hint">
                Lower numbers keep more detail (2–31 in FFmpeg terms).
              </span>
            </div>
          ) : null}
          <div className="option-group">
            <span className="option-label">Saving frames</span>
            <span className="option-hint">
              Each video becomes its own folder of numbered images. Saving asks
              for a destination folder and copies the whole folder into a new,
              uniquely named subfolder — no image is dropped or overwritten.
            </span>
          </div>
        </>
      }
    />
  );
}
