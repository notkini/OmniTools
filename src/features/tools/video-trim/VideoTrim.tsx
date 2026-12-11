import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import { tauriInvokeAdapter } from "../../../shared/fs/invoke";
import {
  VideoBatchTool,
  VIDEO_EXTENSIONS,
  VIDEO_METADATA_COMMAND,
  VIDEO_QUALITY_OPTIONS,
  createVideoStore,
  formatDuration,
  type VideoQuality,
} from "../video-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createVideoStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetVideoTrimStoreForTests(): void {
  store = null;
}

interface DurationReport {
  path?: unknown;
  durationSeconds?: unknown;
}

export default function VideoTrimPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [snapshot, setSnapshot] = useState(() => queueStore.getState());
  const [durations, setDurations] = useState<Map<string, number>>(new Map());
  const [startSeconds, setStartSeconds] = useState("0");
  const [endSeconds, setEndSeconds] = useState("");
  const [quality, setQuality] = useState<VideoQuality>("balanced");
  const requested = useRef(new Set<string>());

  useEffect(
    () => queueStore.subscribe(() => setSnapshot(queueStore.getState())),
    [queueStore],
  );

  // Read real durations with ffprobe so the user trims against actual times.
  // Failures stay silent here — the engine banner and per-file run errors
  // already tell the honest story; no duration is ever fabricated.
  useEffect(() => {
    const missing = snapshot.rows
      .map((row) => row.path)
      .filter((path) => !requested.current.has(path));
    if (missing.length === 0) return;
    for (const path of missing) requested.current.add(path);
    void tauriInvokeAdapter(VIDEO_METADATA_COMMAND, { paths: missing })
      .then((result) => {
        if (!Array.isArray(result)) return;
        setDurations((current) => {
          const next = new Map(current);
          for (const report of result as DurationReport[]) {
            if (
              typeof report?.path === "string" &&
              typeof report.durationSeconds === "number" &&
              Number.isFinite(report.durationSeconds) &&
              report.durationSeconds >= 0
            ) {
              next.set(report.path, report.durationSeconds);
            }
          }
          return next;
        });
      })
      .catch(() => {
        for (const path of missing) requested.current.delete(path);
      });
  }, [snapshot.rows]);

  const buildArgs = useCallback(() => {
    if (startSeconds.trim() === "") {
      return "Enter a trim start in seconds (0 or more).";
    }
    const start = Number(startSeconds);
    if (!Number.isFinite(start) || start < 0) {
      return "The trim start must be zero or a positive number of seconds.";
    }
    if (endSeconds.trim() === "") {
      return "Enter a trim end in seconds.";
    }
    const end = Number(endSeconds);
    if (!Number.isFinite(end) || end <= start) {
      return "The trim end must be greater than the start.";
    }
    return {
      request: {
        op: "trim",
        startSeconds: start,
        endSeconds: end,
        quality,
      },
    };
  }, [endSeconds, quality, startSeconds]);

  const known = snapshot.rows
    .map((row) => durations.get(row.path))
    .filter((duration): duration is number => duration !== undefined);
  const knownTotal = known.reduce((sum, duration) => sum + duration, 0);
  const durationSummary =
    known.length === 0
      ? null
      : snapshot.rows.length === known.length
        ? `${known.length} file${known.length === 1 ? "" : "s"} read locally · ${formatDuration(knownTotal)} total`
        : `${known.length} of ${snapshot.rows.length} durations read · ${formatDuration(knownTotal)} known`;

  return (
    <VideoBatchTool
      store={queueStore}
      dropLabel="Add videos to trim"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Trimmed"
      actionName="Trim"
      actionProgressLabel="Trimming…"
      buildArgs={buildArgs}
      durationByPath={durations}
      options={
        <>
          <div className="option-group">
            <span className="option-label">Trim range (seconds)</span>
            <div className="option-row input-pair">
              <label className="option-label" htmlFor="video-trim-start">
                Start
              </label>
              <input
                id="video-trim-start"
                className="input"
                type="number"
                min={0}
                step={0.01}
                value={startSeconds}
                onChange={(event) => setStartSeconds(event.target.value)}
              />
              <span className="input-pair-x">to</span>
              <label className="option-label" htmlFor="video-trim-end">
                End
              </label>
              <input
                id="video-trim-end"
                className="input"
                type="number"
                min={0}
                step={0.01}
                value={endSeconds}
                onChange={(event) => setEndSeconds(event.target.value)}
                placeholder="e.g. 30"
              />
            </div>
            <span className="option-hint">
              The same range is applied to every queued file. Trim re-encodes
              for frame-accurate cuts and keeps the source container family
              (MOV stays MOV, MKV stays MKV, WebM/OGV becomes WebM, others become
              MP4). The original file is never modified.
            </span>
            {durationSummary !== null ? (
              <span className="option-hint" role="status">
                {durationSummary}
              </span>
            ) : null}
          </div>
          <div className="option-group">
            <label className="option-label" htmlFor="video-trim-quality">
              Quality
            </label>
            <select
              id="video-trim-quality"
              className="select"
              value={quality}
              onChange={(event) => setQuality(event.target.value as VideoQuality)}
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
            <span className="option-label">End beyond a file</span>
            <span className="option-hint">
              The end may exceed a file&apos;s length — FFmpeg simply stops at
              the real end. A start at or beyond the end is reported per file;
              nothing is fabricated.
            </span>
          </div>
        </>
      }
    />
  );
}
