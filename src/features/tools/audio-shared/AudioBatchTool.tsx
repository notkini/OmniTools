/**
 * Shared workspace for the M10 audio tools (convert, compress, trim,
 * metadata, extract).
 *
 * It owns the repeated parts — engine availability, queue filtering, progress,
 * staged saves, clear/discard — so each tool page supplies only its real
 * options and the request body. FFmpeg is a system installation reported by
 * Rust (`audio_engine_info`); a missing engine is an honest banner with a
 * disabled action, never a fake result. This component never touches the
 * filesystem directly.
 */
import { useCallback, useEffect, useMemo, useState, type ReactNode } from "react";
import { FolderOpen, RefreshCw, X } from "lucide-react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Button } from "../../../components/ui/Button";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import { useToast } from "../../../components/feedback/Toast";
import {
  createQueueStore,
  type QueueStore,
  type QueueRow,
} from "../../../shared/queue/store";
import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickAudioDestination,
  pickAudioFiles,
  pickDirectory,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const IMAGE_SAVE_EVENT = "omnitools://image-save";
const DISCARD_COMMAND = "discard_staged";

/** The single batch command every M10 audio tool invokes. */
export const AUDIO_COMMAND = "audio_batch_files";
export const AUDIO_CANCEL_COMMAND = "audio_cancel";
export const AUDIO_PROGRESS_EVENT = "omnitools://audio-progress";
export const AUDIO_ENGINE_COMMAND = "audio_engine_info";
export const AUDIO_METADATA_COMMAND = "audio_metadata";

/** Inputs accepted by conversion, compression, trimming and tag writing.
 * Kept in sync with Rust `AUDIO_INPUT_EXTENSIONS`. */
export const AUDIO_EXTENSIONS: ReadonlySet<string> = new Set([
  "mp3",
  "wav",
  "ogg",
  "oga",
  "opus",
  "flac",
  "m4a",
  "m4b",
  "aac",
  "wma",
  "aiff",
  "aif",
  "alac",
  "mp2",
  "ac3",
  "amr",
]);

/** Inputs accepted by audio extraction. Kept in sync with Rust
 * `VIDEO_INPUT_EXTENSIONS`. Audio-only inputs are conversion, not extraction. */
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

function makeAudioJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `audio-job-${Date.now()}-${fallbackJobCounter}`;
}

/** Creates a page-scoped queue store wired to `audio_batch_files`. */
export function createAudioStore(): QueueStore {
  return createQueueStore({
    invoke: tauriInvokeAdapter,
    listen: tauriListenAdapter,
    makeJobId: makeAudioJobId,
    command: AUDIO_COMMAND,
    cancelCommand: AUDIO_CANCEL_COMMAND,
    progressEvent: AUDIO_PROGRESS_EVENT,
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

/** Wire shape of `audio_engine_info` (Rust `AudioEngineInfo`). */
export interface AudioEngineInfoWire {
  available: boolean;
  ffmpegPath?: string;
  ffprobePath?: string;
  version?: string;
  message?: string;
}

export function parseAudioEngineInfo(value: unknown): AudioEngineInfoWire {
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
        ffmpegPath: typeof wire.ffmpegPath === "string" ? wire.ffmpegPath : undefined,
        ffprobePath: typeof wire.ffprobePath === "string" ? wire.ffprobePath : undefined,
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

function isSaveEvent(
  payload: unknown,
): payload is { stagedFileId: string; destination?: string; kind: "saved" | "saveError" } {
  if (typeof payload !== "object" || payload === null) return false;
  const candidate = payload as { stagedFileId?: unknown; kind?: unknown };
  return (
    typeof candidate.stagedFileId === "string" &&
    (candidate.kind === "saved" || candidate.kind === "saveError")
  );
}

export interface AudioBatchToolProps {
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
  /** Optional native picker (defaults to the shared audio picker). */
  onBrowse?: () => Promise<string[] | null>;
  /** Real durations read locally (ffprobe) for idle rows, keyed by path. */
  durationByPath?: ReadonlyMap<string, number>;
}

export function AudioBatchTool({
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
}: AudioBatchToolProps) {
  const toast = useToast();
  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(new Map());
  const [openDestination, setOpenDestination] = useState<string | null>(null);

  // Engine availability is real data from Rust, never assumed.
  const [engineInfo, setEngineInfo] = useState<AudioEngineInfoWire | null>(null);
  const [engineCheck, setEngineCheck] = useState(0);

  useEffect(() => store.subscribe(() => setSnapshot(store.getState())), [store]);

  useEffect(() => {
    let active = true;
    void tauriInvokeAdapter(AUDIO_ENGINE_COMMAND)
      .then((value) => {
        if (active) setEngineInfo(parseAudioEngineInfo(value));
      })
      .catch((error: unknown) => {
        if (!active) return;
        const toolError = parseToolError(error);
        setEngineInfo({
          available: false,
          message:
            toolError.message ||
            "Could not check for an FFmpeg installation on this machine.",
        });
      });
    return () => {
      active = false;
    };
  }, [engineCheck]);

  const engineReady = engineInfo?.available === true;

  useEffect(() => {
    setSaveStates((current) => {
      let changed = false;
      const next = new Map(current);
      for (const row of snapshot.rows) {
        if (row.status === "done" && row.stagedFileId && !next.has(row.stagedFileId)) {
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
        void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: [stagedFileId] }).catch(
          () => {
            // Best-effort.
          },
        );
      }
    },
    [store],
  );

  const handleSaveFile = useCallback(
    async (stagedFileId: string) => {
      const row = store
        .getState()
        .rows.find((item) => item.stagedFileId === stagedFileId);
      const suggestedName = row?.outputPath ? basenameOf(row.outputPath) : "audio.mp3";
      setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));
      const destination = await pickAudioDestination(suggestedName);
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
        setSaveStates((current) => new Map(current).set(stagedFileId, "saveError"));
      }
    },
    [store, toast],
  );

  const handleSaveAll = useCallback(async () => {
    const currentRows = store.getState().rows;
    const savable = currentRows.filter(
      (row) =>
        row.status === "done" &&
        row.stagedFileId &&
        saveStates.get(row.stagedFileId) !== "saved" &&
        saveStates.get(row.stagedFileId) !== "saving",
    );
    if (savable.length === 0) return;
    const destDir = await pickDirectory();
    if (destDir === null) return;
    const ids = savable.map((row) => row.stagedFileId!) as string[];
    setSaveStates((current) => {
      const next = new Map(current);
      for (const id of ids) next.set(id, "saving");
      return next;
    });
    try {
      const outcomes = (await tauriInvokeAdapter(SAVE_ALL_COMMAND, {
        destDir,
        stagedFileIds: ids,
      })) as ReadonlyArray<{
        kind: "saved" | "saveError";
        stagedFileId: string;
        destination?: string;
      }>;
      let savedCount = 0;
      let firstSavedDestination: string | null = null;
      for (const outcome of outcomes) {
        if (typeof outcome?.stagedFileId !== "string") continue;
        if (outcome.kind === "saved") {
          savedCount += 1;
          if (firstSavedDestination === null && typeof outcome.destination === "string") {
            firstSavedDestination = outcome.destination;
          }
        }
      }
      setSaveStates((current) => {
        const next = new Map(current);
        for (const outcome of outcomes) {
          if (typeof outcome?.stagedFileId !== "string") continue;
          next.set(outcome.stagedFileId, outcome.kind === "saved" ? "saved" : "saveError");
        }
        return next;
      });
      if (savedCount > 0) {
        setOpenDestination(firstSavedDestination ? dirnameOf(firstSavedDestination) : destDir);
        toast(
          `Saved ${savedCount} file${savedCount === 1 ? "" : "s"} to ${dirnameOf(firstSavedDestination ?? destDir)}.`,
          "success",
        );
      } else {
        toast("Save all failed — no files were written. See row errors.", "error");
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`Save all failed: ${toolError.message || "unknown error"}`, "error");
      setSaveStates((current) => {
        const next = new Map(current);
        for (const id of ids) {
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
          duration: durationSeconds !== undefined ? formatDuration(durationSeconds) : undefined,
          stagedFileId: row.stagedFileId,
          outputPath: row.outputPath,
          message: row.message,
          saveState: row.stagedFileId ? saveStates.get(row.stagedFileId) : undefined,
        };
      }),
    [durationByPath, rows, saveStates],
  );

  const engineBlock =
    engineInfo === null ? (
      <span className="option-hint" role="status">
        Checking for a local FFmpeg installation…
      </span>
    ) : engineInfo.available ? (
      <div className="option-group">
        <span className="option-label">Audio engine</span>
        <span className="option-hint" title={engineInfo.ffmpegPath}>
          {engineInfo.version ?? "FFmpeg"} — installed on this machine. Files never leave it.
        </span>
      </div>
    ) : (
      <div className="option-group" role="alert">
        <span className="option-label">FFmpeg not found</span>
        <span className="option-hint">
          {engineInfo.message ??
            "Audio processing needs a local FFmpeg installation with ffprobe. Install it, then check again."}
        </span>
        <span>
          <Button size="sm" onClick={() => {
            setEngineInfo(null);
            setEngineCheck((current) => current + 1);
          }}>
            Check again
          </Button>
        </span>
      </div>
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
      onBrowse={onBrowse ?? pickAudioFiles}
      queue={queue}
      onSave={handleSaveFile}
      onRemove={handleRemovePath}
      options={
        <div className="tool-options">
          {engineBlock}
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
