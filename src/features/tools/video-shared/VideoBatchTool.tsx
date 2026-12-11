/**
 * Shared workspace for the M11 video tools (convert, compress, trim, GIF,
 * frame extraction).
 *
 * It owns the repeated parts — engine availability, queue filtering, progress,
 * staged saves, clear/discard — so each tool page supplies only its real
 * options and the request body. FFmpeg is a system installation reported by
 * Rust (`video_engine_info`); a missing engine is an honest banner with a
 * disabled action, never a fake result. This component never touches the
 * filesystem directly.
 *
 * Frame extraction stages a directory, so its save action copies the whole
 * folder through `video_save_frames`; every other output stages a file and
 * reuses the shared `save_converted` / `save_all_converted` flow.
 */
import {
  useCallback,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { FolderOpen, RefreshCw, X } from "lucide-react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Button } from "../../../components/ui/Button";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import { useToast } from "../../../components/feedback/Toast";
import {
  createQueueStore,
  type QueueRow,
  type QueueStore,
} from "../../../shared/queue/store";
import {
  pickDirectory,
  pickVideoDestination,
  pickVideoFiles,
  tauriInvokeAdapter,
  tauriListenAdapter,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const IMAGE_SAVE_EVENT = "omnitools://image-save";
const DISCARD_COMMAND = "discard_staged";

/** The single batch command every M11 video tool invokes. */
export const VIDEO_COMMAND = "video_batch_files";
export const VIDEO_CANCEL_COMMAND = "video_cancel";
export const VIDEO_PROGRESS_EVENT = "omnitools://video-progress";
export const VIDEO_ENGINE_COMMAND = "video_engine_info";
export const VIDEO_METADATA_COMMAND = "video_metadata";
export const VIDEO_SAVE_FRAMES_COMMAND = "video_save_frames";

/** Inputs accepted by every video tool. Kept in sync with Rust
 * `VIDEO_INPUT_EXTENSIONS`. */
export const VIDEO_EXTENSIONS: ReadonlySet<string> = new Set([
  "mp4",
  "mkv",
  "mov",
  "avi",
  "webm",
  "flv",
  "wmv",
  "m4v",
  "ts",
  "mts",
  "m2ts",
  "3gp",
  "ogv",
]);

type SaveState = "ready" | "saving" | "saved" | "saveError";

let fallbackJobCounter = 0;

function makeVideoJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `video-job-${Date.now()}-${fallbackJobCounter}`;
}

/** Creates a page-scoped queue store wired to `video_batch_files`. */
export function createVideoStore(): QueueStore {
  return createQueueStore({
    invoke: tauriInvokeAdapter,
    listen: tauriListenAdapter,
    makeJobId: makeVideoJobId,
    command: VIDEO_COMMAND,
    cancelCommand: VIDEO_CANCEL_COMMAND,
    progressEvent: VIDEO_PROGRESS_EVENT,
  });
}

export function basenameOf(path: string): string {
  const parts = path.replace(/\\/g, "/").split("/");
  return parts[parts.length - 1] ?? path;
}

function dirnameOf(path: string): string {
  const normalized = path.replace(/\\/g, "/");
  const index = normalized.lastIndexOf("/");
  return index === -1 ? normalized : normalized.slice(0, index);
}

export function extensionOf(path: string): string {
  const name = basenameOf(path);
  const dot = name.lastIndexOf(".");
  return dot === -1 ? "" : name.slice(dot + 1).toLowerCase();
}

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

/** `m:ss` (or `h:mm:ss` for long files) from real ffprobe seconds. */
export function formatDuration(seconds: number): string {
  const safe = Number.isFinite(seconds) && seconds > 0 ? seconds : 0;
  const total = Math.round(safe);
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const secs = total % 60;
  const paddedSeconds = String(secs).padStart(2, "0");
  return hours > 0
    ? `${hours}:${String(minutes).padStart(2, "0")}:${paddedSeconds}`
    : `${minutes}:${paddedSeconds}`;
}

/** Wire shape of `video_engine_info` (Rust `FfmpegEngineInfo`). */
export interface VideoEngineInfoWire {
  available: boolean;
  ffmpegPath?: string;
  ffprobePath?: string;
  version?: string;
  message?: string;
}

export function parseVideoEngineInfo(value: unknown): VideoEngineInfoWire {
  if (typeof value === "object" && value !== null) {
    const wire = value as {
      available?: unknown;
      ffmpegPath?: unknown;
      ffprobePath?: unknown;
      version?: unknown;
      message?: unknown;
    };
    if (typeof wire.available === "boolean") {
      return {
        available: wire.available,
        ffmpegPath:
          typeof wire.ffmpegPath === "string" ? wire.ffmpegPath : undefined,
        ffprobePath:
          typeof wire.ffprobePath === "string" ? wire.ffprobePath : undefined,
        version: typeof wire.version === "string" ? wire.version : undefined,
        message: typeof wire.message === "string" ? wire.message : undefined,
      };
    }
  }
  return {
    available: false,
    message: "The FFmpeg check returned an unexpected response.",
  };
}

/** Real engine availability, checked through Rust on mount and on demand. */
export function useVideoEngineInfo(): {
  info: VideoEngineInfoWire | null;
  recheck: () => void;
} {
  const [info, setInfo] = useState<VideoEngineInfoWire | null>(null);
  const [check, setCheck] = useState(0);

  useEffect(() => {
    let active = true;
    void tauriInvokeAdapter(VIDEO_ENGINE_COMMAND)
      .then((value) => {
        if (active) setInfo(parseVideoEngineInfo(value));
      })
      .catch((error: unknown) => {
        if (!active) return;
        const toolError = parseToolError(error);
        setInfo({
          available: false,
          message:
            toolError.message ||
            "Could not check for an FFmpeg installation on this machine.",
        });
      });
    return () => {
      active = false;
    };
  }, [check]);

  const recheck = useCallback(() => {
    setInfo(null);
    setCheck((current) => current + 1);
  }, []);

  return { info, recheck };
}

export interface VideoEngineStatusProps {
  info: VideoEngineInfoWire | null;
  onRecheck: () => void;
}

/** Honest engine banner shared by every video page. */
export function VideoEngineStatus({
  info,
  onRecheck,
}: VideoEngineStatusProps): ReactNode {
  if (info === null) {
    return (
      <span className="option-hint" role="status">
        Checking for a local FFmpeg installation…
      </span>
    );
  }
  if (info.available) {
    return (
      <div className="option-group">
        <span className="option-label">Video engine</span>
        <span className="option-hint" title={info.ffmpegPath}>
          {info.version ?? "FFmpeg"} — installed on this machine. Files never
          leave it.
        </span>
      </div>
    );
  }
  return (
    <div className="option-group" role="alert">
      <span className="option-label">FFmpeg not found</span>
      <span className="option-hint">
        {info.message ??
          "Video processing needs a local FFmpeg installation with ffprobe. Install it, then check again."}
      </span>
      <span>
        <Button size="sm" onClick={onRecheck}>
          Check again
        </Button>
      </span>
    </div>
  );
}

function isSaveEvent(
  payload: unknown,
): payload is {
  stagedFileId: string;
  destination?: string;
  kind: "saved" | "saveError";
} {
  if (typeof payload !== "object" || payload === null) return false;
  const candidate = payload as { stagedFileId?: unknown; kind?: unknown };
  return (
    typeof candidate.stagedFileId === "string" &&
    (candidate.kind === "saved" || candidate.kind === "saveError")
  );
}

export interface VideoBatchToolProps {
  store: QueueStore;
  dropLabel: string;
  formatHint: string;
  /** Extensions accepted at add time. */
  acceptExtensions: ReadonlySet<string>;
  /** Honest rejection message when a dropped file has the wrong type. */
  acceptMessage: string;
  /** Verb used in success toasts, e.g. "Converted". */
  doneVerb: string;
  /** Primary action label, e.g. "Convert". */
  actionName: string;
  /** Present-continuous label while running, e.g. "Converting…". */
  actionProgressLabel: string;
  /** Tool-specific option groups (no `.tool-options` wrapper). */
  options?: ReactNode;
  preview?: ReactNode;
  /** Builds the extra invoke args (`{ request: … }`) or returns an error. */
  buildArgs: () => Record<string, unknown> | string;
  /** Extra disable condition from tool options (default false). */
  actionDisabled?: boolean;
  /** Optional native picker (defaults to the shared video picker). */
  onBrowse?: () => Promise<string[] | null>;
  /** Real durations read locally (ffprobe) for idle rows, keyed by path. */
  durationByPath?: ReadonlyMap<string, number>;
}

export function VideoBatchTool({
  store,
  dropLabel,
  formatHint,
  acceptExtensions,
  acceptMessage,
  doneVerb,
  actionName,
  actionProgressLabel,
  options,
  preview,
  buildArgs,
  actionDisabled = false,
  onBrowse,
  durationByPath,
}: VideoBatchToolProps) {
  const toast = useToast();
  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(
    new Map(),
  );
  const [openDestination, setOpenDestination] = useState<string | null>(null);

  const { info: engineInfo, recheck: recheckEngine } = useVideoEngineInfo();
  const engineReady = engineInfo?.available === true;

  useEffect(() => store.subscribe(() => setSnapshot(store.getState())), [store]);

  useEffect(() => {
    setSaveStates((current) => {
      let changed = false;
      const next = new Map(current);
      for (const row of snapshot.rows) {
        if (
          row.status === "done" &&
          row.stagedFileId &&
          !next.has(row.stagedFileId)
        ) {
          next.set(row.stagedFileId, "ready");
          changed = true;
        }
      }
      return changed ? next : current;
    });
  }, [snapshot.rows]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    void tauriListenAdapter(IMAGE_SAVE_EVENT, (payload: unknown) => {
      if (!isSaveEvent(payload)) return;
      const state = payload.kind === "saved" ? "saved" : "saveError";
      setSaveStates((current) => new Map(current).set(payload.stagedFileId, state));
      if (payload.kind === "saved" && typeof payload.destination === "string") {
        setOpenDestination(dirnameOf(payload.destination));
      }
    }).then((unlistenFn) => {
      if (active) {
        unlisten = unlistenFn;
      } else {
        unlistenFn();
      }
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  const { rows, phase } = snapshot;
  const isRunning = phase === "running";
  const hasFiles = rows.length > 0;
  const pendingCount = rows.filter((row) => row.status === "idle").length;
  const canRun = hasFiles && pendingCount > 0 && !isRunning && engineReady;

  const handleFiles = useCallback(
    (paths: string[]) => {
      const allowed: string[] = [];
      const rejected: string[] = [];
      for (const path of paths) {
        if (acceptExtensions.has(extensionOf(path))) {
          allowed.push(path);
        } else {
          rejected.push(path);
        }
      }
      if (rejected.length > 0) {
        const names = rejected.map(basenameOf);
        const shown = names.slice(0, 3).join(", ");
        const more = names.length > 3 ? ` and ${names.length - 3} more` : "";
        toast(`${acceptMessage}: ${shown}${more}`, "error");
      }
      if (allowed.length > 0) store.addPaths(allowed);
    },
    [acceptExtensions, acceptMessage, store, toast],
  );

  const actionLabel = isRunning
    ? actionProgressLabel
    : pendingCount > 0
      ? `${actionName} ${pendingCount} file${pendingCount !== 1 ? "s" : ""}`
      : actionName;

  const handleRun = useCallback(async () => {
    if (!canRun) {
      toast(
        !engineReady
          ? "FFmpeg is not available — install it, then check again"
          : isRunning
            ? "A batch is already running"
            : "No files queued",
        "error",
      );
      return;
    }
    const args = buildArgs();
    if (typeof args === "string") {
      toast(args, "error");
      return;
    }
    try {
      await store.run(args);
      const totals = store.getState().totals;
      const failed = totals.failed + totals.canceled;
      if (failed > 0) {
        toast(
          `${doneVerb} with problems — ${failed} file${failed === 1 ? "" : "s"} need attention. See the queue for reasons.`,
          "error",
        );
      } else {
        toast(
          `${doneVerb} ${totals.done} file${totals.done === 1 ? "" : "s"} successfully.`,
          "success",
        );
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`Batch failed: ${toolError.message || "unknown error"}`, "error");
    }
  }, [buildArgs, canRun, doneVerb, engineReady, isRunning, store, toast]);

  const handleCancel = useCallback(async () => {
    await store.cancel();
  }, [store]);

  const handleReset = useCallback(() => {
    const ids = store
      .getState()
      .rows.map((row) => row.stagedFileId)
      .filter((id): id is string => id !== undefined);
    store.reset();
    setSaveStates(new Map());
    setOpenDestination(null);
    if (ids.length > 0) {
      void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: ids }).catch(() => {
        // Best-effort; the staging TempDir also purges on exit.
      });
    }
  }, [store]);

  const handleRemovePath = useCallback(
    (path: string) => {
      const row = store.getState().rows.find((item) => item.path === path);
      store.removePath(path);
      if (row?.stagedFileId) {
        const stagedFileId = row.stagedFileId;
        setSaveStates((current) => {
          const next = new Map(current);
          next.delete(stagedFileId);
          return next;
        });
        void tauriInvokeAdapter(DISCARD_COMMAND, {
          stagedFileIds: [stagedFileId],
        }).catch(() => {
          // Best-effort.
        });
      }
    },
    [store],
  );

  const handleSave = useCallback(
    async (stagedFileId: string) => {
      const row = store
        .getState()
        .rows.find((item) => item.stagedFileId === stagedFileId);
      setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));

      if (row?.frameCount !== undefined) {
        // Frame bundles stage a directory: choose a destination folder and
        // let Rust create a uniquely named subfolder of images.
        const destination = await pickDirectory();
        if (destination === null) {
          setSaveStates((current) => new Map(current).set(stagedFileId, "ready"));
          return;
        }
        try {
          const created = await tauriInvokeAdapter(VIDEO_SAVE_FRAMES_COMMAND, {
            stagedFileId,
            destination,
          });
          if (typeof created === "string") setOpenDestination(created);
          setSaveStates((current) => new Map(current).set(stagedFileId, "saved"));
        } catch (error) {
          const toolError = parseToolError(error);
          toast(`Save failed: ${toolError.message || "unknown error"}`, "error");
          setSaveStates((current) =>
            new Map(current).set(stagedFileId, "saveError"),
          );
        }
        return;
      }

      const suggestedName = row?.outputPath
        ? basenameOf(row.outputPath)
        : "video.mp4";
      const destination = await pickVideoDestination(suggestedName);
      if (destination === null) {
        setSaveStates((current) => new Map(current).set(stagedFileId, "ready"));
        return;
      }
      try {
        await tauriInvokeAdapter(SAVE_COMMAND, { stagedFileId, destination });
        setSaveStates((current) => new Map(current).set(stagedFileId, "saved"));
        setOpenDestination(dirnameOf(destination));
      } catch (error) {
        const toolError = parseToolError(error);
        toast(`Save failed: ${toolError.message || "unknown error"}`, "error");
        setSaveStates((current) =>
          new Map(current).set(stagedFileId, "saveError"),
        );
      }
    },
    [store, toast],
  );

  const handleSaveAll = useCallback(async () => {
    const savable = store.getState().rows.filter(
      (row) =>
        row.status === "done" &&
        row.stagedFileId &&
        saveStates.get(row.stagedFileId) === "ready",
    );
    if (savable.length === 0) return;
    const destDir = await pickDirectory();
    if (destDir === null) return;

    const fileIds: string[] = [];
    const frameIds: string[] = [];
    for (const row of savable) {
      if (row.stagedFileId === undefined) continue;
      if (row.frameCount !== undefined) frameIds.push(row.stagedFileId);
      else fileIds.push(row.stagedFileId);
    }

    setSaveStates((current) => {
      const next = new Map(current);
      for (const id of [...fileIds, ...frameIds]) next.set(id, "saving");
      return next;
    });

    let saved = 0;
    let failed = 0;
    try {
      if (fileIds.length > 0) {
        const outcomes = (await tauriInvokeAdapter(SAVE_ALL_COMMAND, {
          destDir,
          stagedFileIds: fileIds,
        })) as ReadonlyArray<{
          kind: "saved" | "saveError";
          stagedFileId: string;
          destination?: string;
        }>;
        const savedIds: string[] = [];
        const errorIds: string[] = [];
        for (const outcome of outcomes) {
          if (typeof outcome?.stagedFileId !== "string") continue;
          if (outcome.kind === "saved") savedIds.push(outcome.stagedFileId);
          else errorIds.push(outcome.stagedFileId);
        }
        setSaveStates((current) => {
          const next = new Map(current);
          for (const id of savedIds) next.set(id, "saved");
          for (const id of errorIds) next.set(id, "saveError");
          return next;
        });
        saved += savedIds.length;
        failed += errorIds.length;
      }
      for (const id of frameIds) {
        try {
          await tauriInvokeAdapter(VIDEO_SAVE_FRAMES_COMMAND, {
            stagedFileId: id,
            destination: destDir,
          });
          saved += 1;
          setSaveStates((current) => new Map(current).set(id, "saved"));
        } catch {
          failed += 1;
          setSaveStates((current) => new Map(current).set(id, "saveError"));
        }
      }
      if (saved > 0) {
        setOpenDestination(destDir);
        toast(
          `Saved ${saved} output${saved === 1 ? "" : "s"} to ${destDir}${failed > 0 ? ` — ${failed} failed` : ""}.`,
          failed > 0 ? "error" : "success",
        );
      } else {
        toast("Save all failed — no outputs were written. See row errors.", "error");
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`Save all failed: ${toolError.message || "unknown error"}`, "error");
      setSaveStates((current) => {
        const next = new Map(current);
        for (const id of [...fileIds, ...frameIds]) {
          if (next.get(id) === "saving") next.set(id, "saveError");
        }
        return next;
      });
    }
  }, [saveStates, store, toast]);

  const handleOpenLocation = useCallback(async () => {
    if (openDestination === null) return;
    try {
      await openPath(openDestination);
    } catch {
      toast("Could not open the output location.", "error");
    }
  }, [openDestination, toast]);

  const savableCount = rows.filter(
    (row) =>
      row.status === "done" &&
      row.stagedFileId &&
      saveStates.get(row.stagedFileId) === "ready",
  ).length;

  const queue = useMemo(
    () =>
      rows.map((row: QueueRow) => {
        const sourceFormat = extensionOf(row.path).toUpperCase();
        const durationSeconds = row.durationSeconds ?? durationByPath?.get(row.path);
        return {
          id: row.id,
          path: row.path,
          name: row.name,
          status: row.status,
          size: row.sizeBytes !== undefined ? formatBytes(row.sizeBytes) : undefined,
          format: row.format ?? (sourceFormat !== "" ? sourceFormat : undefined),
          dimensions: row.dimensions,
          duration:
            durationSeconds !== undefined ? formatDuration(durationSeconds) : undefined,
          frameCount: row.frameCount,
          stagedFileId: row.stagedFileId,
          outputPath: row.outputPath,
          message: row.message,
          saveState: row.stagedFileId ? saveStates.get(row.stagedFileId) : undefined,
        };
      }),
    [durationByPath, rows, saveStates],
  );

  const secondaryActions = (
    <>
      {openDestination !== null && !isRunning ? (
        <button
          type="button"
          className="action-button action-button--secondary"
          onClick={() => void handleOpenLocation()}
        >
          <FolderOpen size={16} strokeWidth={1.75} aria-hidden="true" />
          Open output location
        </button>
      ) : null}
      {isRunning ? (
        <button
          type="button"
          className="action-button action-button--secondary"
          onClick={handleCancel}
        >
          <X size={16} strokeWidth={1.75} aria-hidden="true" />
          Cancel
        </button>
      ) : null}
      {!isRunning && snapshot.totals.total > 0 ? (
        <button
          type="button"
          className="action-button action-button--secondary"
          onClick={handleReset}
        >
          <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
          Clear results
        </button>
      ) : null}
      {savableCount > 0 && !isRunning ? (
        <Button size="sm" onClick={handleSaveAll}>
          Save all ({savableCount})
        </Button>
      ) : null}
    </>
  );

  return (
    <ToolWorkspace
      dropLabel={dropLabel}
      formatHint={formatHint}
      multiple
      onFiles={handleFiles}
      onBrowse={onBrowse ?? pickVideoFiles}
      queue={queue}
      onSave={handleSave}
      onRemove={handleRemovePath}
      options={
        <div className="tool-options">
          <VideoEngineStatus info={engineInfo} onRecheck={recheckEngine} />
          {options}
        </div>
      }
      preview={preview}
      actionLabel={actionLabel}
      onAction={handleRun}
      actionDisabled={!canRun || actionDisabled}
      secondaryActions={secondaryActions}
    />
  );
}
