/**
 * Shared workspace for the M9 advanced image tools (compress, crop,
 * watermark, metadata strip, favicon, Base64).
 *
 * It owns the boring, repeated parts — queue filtering, progress, thumbnails,
 * staged saves, clear/discard — so each tool page only supplies its real
 * options and the request body. All pixel work stays in Rust; this component
 * never touches the filesystem directly.
 */
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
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
  pickDirectory,
  pickImageDestination,
  pickImageFiles,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const IMAGE_SAVE_EVENT = "omnitools://image-save";
const THUMBNAIL_COMMAND = "image_thumbnail";
const DISCARD_COMMAND = "discard_staged";

/** The single batch command every M9 tool invokes. */
export const IMAGEEX_COMMAND = "imageex_batch_files";
export const IMAGEEX_PROGRESS_EVENT = "omnitools://image-progress";

type SaveState = "ready" | "saving" | "saved" | "saveError";

/** Wire value → display label; unknown values fall back to the wire value. */
const WIRE_FORMAT_LABELS: Record<string, string> = {
  png: "PNG",
  jpeg: "JPEG",
  webp: "WebP",
  gif: "GIF",
  tiff: "TIFF",
  ico: "ICO",
  bmp: "BMP",
  avif: "AVIF",
  svg: "SVG",
};

let fallbackJobCounter = 0;

function makeImageJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `imageex-job-${Date.now()}-${fallbackJobCounter}`;
}

/** Creates the page-scoped queue store wired to `imageex_batch_files`. */
export function createImageExStore(): QueueStore {
  return createQueueStore({
    invoke: tauriInvokeAdapter,
    listen: tauriListenAdapter,
    makeJobId: makeImageJobId,
    command: IMAGEEX_COMMAND,
    cancelCommand: "image_cancel",
    progressEvent: IMAGEEX_PROGRESS_EVENT,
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

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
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

export interface ImageBatchToolProps {
  store: QueueStore;
  dropLabel: string;
  formatHint: string;
  /** Extensions accepted at add time. Empty means every file is accepted. */
  acceptExtensions: ReadonlySet<string>;
  /** Honest rejection message when a dropped file has the wrong type. */
  acceptMessage: string;
  /** Verb used in toasts, e.g. "Compressed". */
  doneVerb: string;
  /** Primary action label, e.g. "Compress". */
  actionName: string;
  /** Present-continuous label while running, e.g. "Compressing…". */
  actionProgressLabel: string;
  options?: ReactNode;
  preview?: ReactNode;
  /** Builds the extra invoke args (`{ request: … }`) or returns an error. */
  buildArgs: () => Record<string, unknown> | string;
  /** Extra disable condition from tool options (default false). */
  actionDisabled?: boolean;
  /** Optional native picker (defaults to the shared image picker). */
  onBrowse?: () => Promise<string[] | null>;
  /** Fetch staged thumbnails (default true; Base64 text rows just skip). */
  showThumbnails?: boolean;
}

export function ImageBatchTool({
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
  showThumbnails = true,
}: ImageBatchToolProps) {
  const toast = useToast();
  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(new Map());
  const [previews, setPreviews] = useState<Map<string, string>>(new Map());
  const [openDestination, setOpenDestination] = useState<string | null>(null);
  const thumbnailRequests = useRef(new Set<string>());

  useEffect(() => store.subscribe(() => setSnapshot(store.getState())), [store]);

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
    if (!showThumbnails) return;
    for (const row of snapshot.rows) {
      const stagedFileId = row.stagedFileId;
      if (
        row.status !== "done" ||
        !stagedFileId ||
        thumbnailRequests.current.has(stagedFileId)
      ) {
        continue;
      }
      thumbnailRequests.current.add(stagedFileId);
      void tauriInvokeAdapter(THUMBNAIL_COMMAND, { stagedFileId })
        .then((result) => {
          if (typeof result !== "string") return;
          setPreviews((current) => new Map(current).set(stagedFileId, result));
        })
        .catch(() => {
          // Text outputs (Base64) have no thumbnail; the row stays honest.
        });
    }
  }, [snapshot.rows, showThumbnails]);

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
  const canRun = hasFiles && pendingCount > 0 && !isRunning;

  const handleFiles = useCallback(
    (paths: string[]) => {
      const allowed: string[] = [];
      const rejected: string[] = [];
      for (const path of paths) {
        if (acceptExtensions.size === 0 || acceptExtensions.has(extensionOf(path))) {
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
        isRunning ? "A batch is already running" : "No files queued",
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
  }, [buildArgs, canRun, doneVerb, isRunning, store, toast]);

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
    setPreviews(new Map());
    thumbnailRequests.current.clear();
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
        thumbnailRequests.current.delete(stagedFileId);
        setPreviews((current) => {
          const next = new Map(current);
          next.delete(stagedFileId);
          return next;
        });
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
      const suggestedName = row?.outputPath ? basenameOf(row.outputPath) : "image.png";
      setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));
      const destination = await pickImageDestination(suggestedName);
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
      rows.map((row: QueueRow) => ({
        id: row.id,
        path: row.path,
        name: row.name,
        status: row.status,
        size: row.sizeBytes !== undefined ? formatBytes(row.sizeBytes) : undefined,
        format: row.format ? (WIRE_FORMAT_LABELS[row.format] ?? row.format) : undefined,
        dimensions: row.dimensions,
        stagedFileId: row.stagedFileId,
        outputPath: row.outputPath,
        preview: row.stagedFileId ? previews.get(row.stagedFileId) : undefined,
        message: row.message,
        saveState: row.stagedFileId ? saveStates.get(row.stagedFileId) : undefined,
      })),
    [previews, rows, saveStates],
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
      onBrowse={onBrowse ?? pickImageFiles}
      queue={queue}
      onSave={handleSaveFile}
      onRemove={handleRemovePath}
      options={options}
      preview={preview}
      actionLabel={actionLabel}
      onAction={handleRun}
      actionDisabled={!canRun || actionDisabled}
      secondaryActions={secondaryActions}
    />
  );
}
