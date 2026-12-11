import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import { tauriInvokeAdapter } from "../../../shared/fs/invoke";
import {
  VideoBatchTool,
  VIDEO_EXTENSIONS,
  VIDEO_METADATA_COMMAND,
  createVideoStore,
  formatDuration,
} from "../video-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createVideoStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetVideoGifStoreForTests(): void {
  store = null;
}

interface DurationReport {
  path?: unknown;
  durationSeconds?: unknown;
}

export default function VideoGifPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [snapshot, setSnapshot] = useState(() => queueStore.getState());
  const [durations, setDurations] = useState<Map<string, number>>(new Map());
  const [startSeconds, setStartSeconds] = useState("0");
  const [endSeconds, setEndSeconds] = useState("");
  const [fps, setFps] = useState("15");
  const [width, setWidth] = useState("");
  const requested = useRef(new Set<string>());

  useEffect(
    () => queueStore.subscribe(() => setSnapshot(queueStore.getState())),
    [queueStore],
  );

  // Real durations for the range summary; no fabricated values.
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
      return "Enter a GIF start in seconds (0 or more).";
    }
    const start = Number(startSeconds);
    if (!Number.isFinite(start) || start < 0) {
      return "The GIF start must be zero or a positive number of seconds.";
    }
    if (endSeconds.trim() === "") {
      return "Enter a GIF end in seconds.";
    }
    const end = Number(endSeconds);
    if (!Number.isFinite(end) || end <= start) {
      return "The GIF end must be greater than the start.";
    }
    const frameRate = Number(fps);
    if (!Number.isInteger(frameRate) || frameRate < 1 || frameRate > 30) {
      return "The GIF frame rate must be a whole number between 1 and 30 fps.";
    }
    let gifWidth: number | undefined;
    if (width.trim() !== "") {
      const parsed = Number(width);
      if (!Number.isInteger(parsed) || parsed < 16 || parsed > 1920) {
        return "The GIF width must be a whole number between 16 and 1920 px (or blank for the source width).";
      }
      gifWidth = parsed;
    }
    return {
      request: {
        op: "gif",
        startSeconds: start,
        endSeconds: end,
        gifFps: frameRate,
        ...(gifWidth !== undefined ? { gifWidth } : {}),
      },
    };
  }, [endSeconds, fps, startSeconds, width]);

  const known = snapshot.rows
    .map((row) => durations.get(row.path))
    .filter((duration): duration is number => duration !== undefined);
  const knownTotal = known.reduce((sum, duration) => sum + duration, 0);
  const rangeLength = Number(endSeconds) - Number(startSeconds);
  const estimatedFrames =
    Number.isFinite(rangeLength) && rangeLength > 0 && Number(fps) > 0
      ? Math.round(rangeLength * Number(fps))
      : null;
  const durationSummary =
    known.length === 0
      ? null
      : snapshot.rows.length === known.length
        ? `${known.length} file${known.length === 1 ? "" : "s"} read locally · ${formatDuration(knownTotal)} total`
        : `${known.length} of ${snapshot.rows.length} durations read · ${formatDuration(knownTotal)} known`;

  return (
    <VideoBatchTool
      store={queueStore}
      dropLabel="Add videos to turn into GIFs"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Created"
      actionName="Make GIF"
      actionProgressLabel="Making GIFs…"
      buildArgs={buildArgs}
      durationByPath={durations}
      options={
        <>
          <div className="option-group">
            <span className="option-label">GIF range (seconds)</span>
            <div className="option-row input-pair">
              <label className="option-label" htmlFor="video-gif-start">
                Start
              </label>
              <input
                id="video-gif-start"
                className="input"
                type="number"
                min={0}
                step={0.01}
                value={startSeconds}
                onChange={(event) => setStartSeconds(event.target.value)}
              />
              <span className="input-pair-x">to</span>
              <label className="option-label" htmlFor="video-gif-end">
                End
              </label>
              <input
                id="video-gif-end"
                className="input"
                type="number"
                min={0}
                step={0.01}
                value={endSeconds}
                onChange={(event) => setEndSeconds(event.target.value)}
                placeholder="e.g. 5"
              />
            </div>
            <span className="option-hint">
              The same range is applied to every queued file. A GIF is built
              from a real palette (256 colours) for smoother gradients.
            </span>
            {durationSummary !== null ? (
              <span className="option-hint" role="status">
                {durationSummary}
              </span>
            ) : null}
          </div>
          <div className="option-group">
            <label className="option-label" htmlFor="video-gif-fps">
              Frame rate
            </label>
            <input
              id="video-gif-fps"
              className="input"
              type="number"
              min={1}
              max={30}
              step={1}
              value={fps}
              onChange={(event) => setFps(event.target.value)}
            />
            <span className="option-hint">
              Between 1 and 30 fps. Lower values make smaller GIFs.
              {estimatedFrames !== null
                ? ` This range would need about ${estimatedFrames} frames.`
                : ""}
            </span>
          </div>
          <div className="option-group">
            <label className="option-label" htmlFor="video-gif-width">
              Width cap (optional)
            </label>
            <input
              id="video-gif-width"
              className="input"
              type="number"
              min={16}
              max={1920}
              step={1}
              value={width}
              onChange={(event) => setWidth(event.target.value)}
              placeholder="Source width"
            />
            <span className="option-hint">
              Blank keeps the source width. A cap only shrinks larger videos —
              it never upscales.
            </span>
            <span className="option-hint">
              A GIF needing more than 10,000 frames is refused per file —
              shorten the range or lower the frame rate.
            </span>
          </div>
        </>
      }
    />
  );
}
