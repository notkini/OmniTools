import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowDown, ArrowUp, FileQuestion, FolderOpen, RefreshCw, X } from "lucide-react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Button } from "../../../components/ui/Button";
import { IconButton } from "../../../components/ui/IconButton";
import { Select } from "../../../components/ui/Select";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import type { FileQueueItem, SaveState } from "../../../components/ui/FileQueue";
import { useToast } from "../../../components/feedback/Toast";
import { createQueueStore, type QueueStore } from "../../../shared/queue/store";
import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickDirectory,
  pickPdfFiles,
  pickPdfDestination,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const BATCH_COMMAND = "pdf_batch_files";
const BATCH_CANCEL_COMMAND = "pdf_cancel";
const PDF_PROGRESS_EVENT = "omnitools://pdf-progress";
const MERGE_COMMAND = "pdf_merge";
const INFO_COMMAND = "pdf_info";
/** Shared staged-output save flow (one staging manager serves every tool). */
const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const DISCARD_COMMAND = "discard_staged";

type PdfToolOp = "merge" | "split" | "extract" | "rotate" | "reorder";
type SplitMode = "range" | "page";

const OP_SELECT_OPTIONS = [
  { value: "merge", label: "Merge — combine PDFs into one" },
  { value: "split", label: "Split — pages into separate PDFs" },
  { value: "extract", label: "Extract — selected pages into one PDF" },
  { value: "rotate", label: "Rotate — turn selected pages" },
  { value: "reorder", label: "Reorder — rearrange pages" },
] as const satisfies ReadonlyArray<{ value: PdfToolOp; label: string }>;

const OP_ACTION_VERBS: Record<PdfToolOp, string> = {
  merge: "Merge",
  split: "Split",
  extract: "Extract",
  rotate: "Rotate",
  reorder: "Reorder",
};

const SPLIT_MODE_OPTIONS = [
  { value: "range", label: "One file per range" },
  { value: "page", label: "One file per page" },
] as const satisfies ReadonlyArray<{ value: SplitMode; label: string }>;

let fallbackJobCounter = 0;

function makePdfJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `pdf-job-${Date.now()}-${fallbackJobCounter}`;
}

/**
 * Single page-scoped store, created once per app session — same pattern as
 * File Hasher and Image Converter.
 */
let pdfQueueStore: QueueStore | null = null;
function loadPdfQueueStore(): QueueStore {
  if (pdfQueueStore === null) {
    pdfQueueStore = createQueueStore({
      invoke: tauriInvokeAdapter,
      listen: tauriListenAdapter,
      makeJobId: makePdfJobId,
      command: BATCH_COMMAND,
      cancelCommand: BATCH_CANCEL_COMMAND,
      progressEvent: PDF_PROGRESS_EVENT,
    });
  }
  return pdfQueueStore;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetPdfQueueStoreForTests(): void {
  pdfQueueStore = null;
}

function basenameOf(path: string): string {
  const parts = path.replace(/\\/g, "/").split("/");
  return parts[parts.length - 1] ?? path;
}

function dirnameOf(path: string): string {
  const normalized = path.replace(/\\/g, "/");
  const index = normalized.lastIndexOf("/");
  return index === -1 ? normalized : normalized.slice(0, index);
}

/** Only PDF files enter this tool — everything else is refused explicitly. */
function isPdfPath(path: string): boolean {
  const name = basenameOf(path);
  const dot = name.lastIndexOf(".");
  return dot !== -1 && name.slice(dot + 1).toLowerCase() === "pdf";
}

function splitPdfPaths(paths: readonly string[]): { allowed: string[]; rejected: string[] } {
  const allowed: string[] = [];
  const rejected: string[] = [];
  for (const path of paths) {
    if (isPdfPath(path)) {
      allowed.push(path);
    } else {
      rejected.push(path);
    }
  }
  return { allowed, rejected };
}

/** Wire shape of a completed `pdf_merge` (Rust `MergeOutcome::Completed`). */
interface MergeResultWire {
  kind: "completed";
  outputPath: string;
  stagedFileId: string;
  pageCount: number;
  skipped: readonly { path: string; error: { code: string; message: string } }[];
}

/** Wire shape of a rejected `pdf_merge` (Rust `MergeFailure`) — parsed in
 * `parseMergeFailure` below, so no named type is exported for it. */

/** The honest failure payload: every unreadable file with its real reason. */
interface MergeFailureState {
  message: string;
  failures: readonly { path: string; message: string }[];
}

function parseMergeFailure(value: unknown): MergeFailureState {
  if (typeof value === "object" && value !== null) {
    const wire = value as {
      message?: string;
      error?: { code?: string; message?: string };
      failures?: readonly { path: string; error: { code: string; message: string } }[];
    };
    const failures = (wire.failures ?? [])
      .filter((item) => typeof item?.path === "string" && typeof item?.error?.message === "string")
      .map((item) => ({ path: item.path, message: item.error.message }));
    const message =
      typeof wire.error?.message === "string" && wire.error.message !== ""
        ? wire.error.message
        : typeof wire.message === "string" && wire.message !== ""
          ? wire.message
          : parseToolError(value).message;
    return { message: message || "The merge failed.", failures };
  }
  return { message: parseToolError(value).message, failures: [] };
}

export default function PdfEssentialsPage() {
  const toast = useToast();
  const store = useMemo(() => loadPdfQueueStore(), []);
  const [op, setOp] = useState<PdfToolOp>("merge");
  const [rangesSpec, setRangesSpec] = useState("");
  const [splitMode, setSplitMode] = useState<SplitMode>("range");
  const [pagesSpec, setPagesSpec] = useState("");
  const [rotateDegrees, setRotateDegrees] = useState<90 | 180 | 270>(90);
  const [orderSpec, setOrderSpec] = useState("");

  // Batch-operation state (queue store drives split/extract/rotate/reorder).
  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(new Map());
  const [openDestination, setOpenDestination] = useState<string | null>(null);

  // Merge-mode state — a separate ordered list, not the queue store: merge
  // is one-shot and order-sensitive, so it keeps its own honest state.
  const [mergeEntries, setMergeEntries] = useState<string[]>([]);
  const [skipInvalidSoftly, setSkipInvalidSoftly] = useState(false);
  const [mergeBusy, setMergeBusy] = useState(false);
  const [mergeResult, setMergeResult] = useState<MergeResultWire | null>(null);
  const [mergeFailure, setMergeFailure] = useState<MergeFailureState | null>(null);

  // Real page counts per input path, read from Rust before anything runs.
  const [pageCounts, setPageCounts] = useState<Map<string, number>>(new Map());
  const infoRequests = useRef(new Set<string>());

  useEffect(() => {
    return store.subscribe(() => setSnapshot(store.getState()));
  }, [store]);

  // Read honest page counts (pdf_info) for every visible PDF not yet read.
  useEffect(() => {
    const candidates: string[] =
      op === "merge"
        ? mergeEntries
        : snapshot.rows
            .filter((row) => row.status !== "canceled" && row.status !== "error")
            .map((row) => row.path);
    const toFetch = candidates.filter((path) => !infoRequests.current.has(path));
    for (const path of toFetch) {
      infoRequests.current.add(path);
      void tauriInvokeAdapter(INFO_COMMAND, { path })
        .then((result) => {
          if (
            typeof result === "object" &&
            result !== null &&
            typeof (result as { pageCount?: unknown }).pageCount === "number"
          ) {
            const pageCount = (result as { pageCount: number }).pageCount;
            setPageCounts((current) => new Map(current).set(path, pageCount));
          }
        })
        .catch(() => {
          // Unreadable (corrupt/encrypted) — the count stays unknown and the
          // run reports the real reason per file. No fabricated counts.
        });
    }
  }, [op, mergeEntries, snapshot.rows]);

  const { rows, phase } = snapshot;
  const isRunning = phase === "running";
  const pendingCount = rows.filter((row) => row.status === "idle").length;

  const handleFiles = useCallback(
    (paths: string[]) => {
      const { allowed, rejected } = splitPdfPaths(paths);
      if (rejected.length > 0) {
        const names = rejected.map(basenameOf);
        const shown = names.slice(0, 3).join(", ");
        const more = names.length > 3 ? ` and ${names.length - 3} more` : "";
        toast(
          `Not allowed: ${shown}${more} — only PDF files can be added.`,
          "error",
        );
      }
      if (allowed.length === 0) return;
      if (op === "merge") {
        setMergeEntries((current) => {
          const existing = new Set(current);
          const fresh = allowed.filter((path) => !existing.has(path));
          return fresh.length > 0 ? [...current, ...fresh] : current;
        });
      } else {
        store.addPaths(allowed);
      }
    },
    [op, store, toast],
  );

  const handleMove = useCallback((path: string, direction: -1 | 1) => {
    setMergeEntries((current) => {
      const index = current.indexOf(path);
      const target = index + direction;
      if (index === -1 || target < 0 || target >= current.length) return current;
      const next = [...current];
      next[index] = next[target]!;
      next[target] = current[index]!;
      return next;
    });
  }, []);

  const handleRemoveMergeEntry = useCallback((path: string) => {
    setMergeEntries((current) => current.filter((entry) => entry !== path));
  }, []);

  const handleCancel = useCallback(async () => {
    await store.cancel();
  }, [store]);

  const stagedIdsOfBatch = useCallback(() => {
    const ids: string[] = [];
    for (const row of store.getState().rows) {
      if (row.stagedFileId) ids.push(row.stagedFileId);
      for (const output of row.outputs ?? []) ids.push(output.stagedFileId);
    }
    return ids;
  }, [store]);

  const handleReset = useCallback(() => {
    if (op === "merge") {
      setMergeEntries([]);
      setMergeResult(null);
      setMergeFailure(null);
      if (mergeResult) {
        void tauriInvokeAdapter(DISCARD_COMMAND, {
          stagedFileIds: [mergeResult.stagedFileId],
        }).catch(() => {
          // Best-effort housekeeping; TempDir purges on exit anyway.
        });
      }
    } else {
      const ids = stagedIdsOfBatch();
      store.reset();
      setSaveStates(new Map());
      if (ids.length > 0) {
        void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: ids }).catch(() => {
          // Best-effort housekeeping.
        });
      }
    }
    infoRequests.current.clear();
    setPageCounts(new Map());
    setOpenDestination(null);
  }, [mergeResult, op, stagedIdsOfBatch, store]);

  const handleRemovePath = useCallback(
    (path: string) => {
      const row = store.getState().rows.find((item) => item.path === path);
      store.removePath(path);
      const ids: string[] = [];
      if (row?.stagedFileId) ids.push(row.stagedFileId);
      for (const output of row?.outputs ?? []) ids.push(output.stagedFileId);
      if (ids.length > 0) {
        void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: ids }).catch(() => {
          // Best-effort housekeeping.
        });
      }
      setSaveStates((current) => {
        const next = new Map(current);
        for (const id of ids) next.delete(id);
        return next;
      });
    },
    [store],
  );

  // ---------- batch run ----------

  const canRunBatch = op !== "merge" && rows.length > 0 && pendingCount > 0 && !isRunning;

  const handleRun = useCallback(async () => {
    if (op === "merge") return;

    const specValid =
      (op !== "split" || rangesSpec.trim() !== "") &&
      (op !== "reorder" || orderSpec.trim() !== "");
    if (!specValid) {
      toast("Enter the page specification first — it tells Rust exactly which pages to touch.", "error");
      return;
    }

    // Wire shapes deserialize straight into Rust's tagged `PdfOp`.
    const opArg: Record<string, unknown> =
      op === "split"
        ? { op: "split", ranges: rangesSpec.trim(), mode: splitMode }
        : op === "extract"
          ? { op: "extract", pages: pagesSpec.trim() }
          : op === "rotate"
            ? { op: "rotate", degrees: rotateDegrees, pages: pagesSpec.trim() }
            : { op: "reorder", order: orderSpec.trim() };

    try {
      await store.run({ op: opArg });
      const totals = store.getState().totals;
      const failed = totals.failed + totals.canceled;
      if (failed > 0) {
        toast(
          `${OP_ACTION_VERBS[op]} finished with problems — ${failed} file${failed === 1 ? "" : "s"} need attention. See the queue for reasons.`,
          "error",
        );
      } else {
        toast(`${OP_ACTION_VERBS[op]} processed ${totals.done} file${totals.done === 1 ? "" : "s"}.`, "success");
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`${OP_ACTION_VERBS[op]} failed: ${toolError.message || "unknown error"}`, "error");
    }
  }, [op, orderSpec, pagesSpec, rangesSpec, rotateDegrees, splitMode, store, toast]);

  // ---------- merge ----------

  const canMerge = op === "merge" && !mergeBusy && mergeEntries.length >= 2;

  const handleMerge = useCallback(async () => {
    if (!canMerge) {
      toast("Add at least two PDF files to merge.", "error");
      return;
    }
    setMergeBusy(true);
    setMergeFailure(null);
    try {
      // Wire contract: `skip_invalid_softly` binds from `skipInvalidSoftly`.
      const result = (await tauriInvokeAdapter(MERGE_COMMAND, {
        paths: mergeEntries,
        skipInvalidSoftly,
      })) as MergeResultWire;
      if (result?.kind !== "completed" || typeof result.stagedFileId !== "string") {
        const failure = parseMergeFailure(result);
        setMergeFailure(failure);
        toast(`Merge failed: ${failure.message}`, "error");
        return;
      }
      setMergeResult(result);
      setOpenDestination(dirnameOf(result.outputPath));
      const skipped = result.skipped?.length ?? 0;
      if (skipped > 0) {
        toast(
          `Merged into ${result.pageCount} pages — ${skipped} file${skipped === 1 ? " was" : "s were"} skipped (listed below).`,
          "error",
        );
      } else {
        toast(`Merged ${mergeEntries.length} files into ${result.pageCount} pages.`, "success");
      }
    } catch (error) {
      const failure = parseMergeFailure(error);
      setMergeFailure(failure);
      toast(`Merge failed: ${failure.message}`, "error");
    } finally {
      setMergeBusy(false);
    }
  }, [canMerge, mergeEntries, skipInvalidSoftly, toast]);

  // ---------- saving ----------

  const saveBatchOutput = useCallback(
    async (stagedFileId: string) => {
      let suggestedName = "document.pdf";
      for (const row of store.getState().rows) {
        for (const output of row.outputs ?? []) {
          if (output.stagedFileId === stagedFileId) {
            suggestedName = basenameOf(output.outputPath);
          }
        }
      }
      setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));
      const destination = await pickPdfDestination(suggestedName);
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

  const saveMergedResult = useCallback(async () => {
    if (mergeResult === null) return;
    const stagedFileId = mergeResult.stagedFileId;
    setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));
    const destination = await pickPdfDestination(basenameOf(mergeResult.outputPath));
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
  }, [mergeResult, toast]);

  const handleSaveAll = useCallback(async () => {
    let ids: string[] = [];
    if (op === "merge") {
      if (mergeResult && (saveStates.get(mergeResult.stagedFileId) ?? "ready") === "ready") {
        ids = [mergeResult.stagedFileId];
      }
    } else {
      for (const row of store.getState().rows) {
        for (const output of row.outputs ?? []) {
          if ((saveStates.get(output.stagedFileId) ?? "ready") === "ready") {
            ids.push(output.stagedFileId);
          }
        }
      }
    }
    if (ids.length === 0) return;
    const destDir = await pickDirectory();
    if (destDir === null) return;
    setSaveStates((current) => {
      const next = new Map(current);
      for (const id of ids) next.set(id, "saving");
      return next;
    });
    try {
      // Wire contract (shared staging flow): destDir + stagedFileIds.
      const outcomes = (await tauriInvokeAdapter(SAVE_ALL_COMMAND, {
        destDir,
        stagedFileIds: ids,
      })) as ReadonlyArray<{ kind: "saved" | "saveError"; stagedFileId: string }>;
      let savedCount = 0;
      setSaveStates((current) => {
        const next = new Map(current);
        for (const outcome of outcomes) {
          if (typeof outcome?.stagedFileId !== "string") continue;
          if (outcome.kind === "saved") savedCount += 1;
          next.set(outcome.stagedFileId, outcome.kind === "saved" ? "saved" : "saveError");
        }
        return next;
      });
      if (savedCount > 0) {
        setOpenDestination(destDir);
        toast(
          `Saved ${savedCount} file${savedCount === 1 ? "" : "s"} to ${destDir}.`,
          "success",
        );
      } else {
        toast("Save all failed — no files were written.", "error");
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
  }, [mergeResult, op, saveStates, store, toast]);

  const handleOpenLocation = useCallback(async () => {
    if (openDestination === null) return;
    try {
      await openPath(openDestination);
    } catch {
      toast("Could not open the output location.", "error");
    }
  }, [openDestination, toast]);

  // ---------- derived render state ----------

  const actionLabel =
    op === "merge"
      ? mergeBusy
        ? "Merging…"
        : `Merge ${mergeEntries.length} PDF${mergeEntries.length === 1 ? "" : "s"}`
      : isRunning
        ? `${OP_ACTION_VERBS[op]}ing…`
        : pendingCount > 0
          ? `${OP_ACTION_VERBS[op]} ${pendingCount} file${pendingCount === 1 ? "" : "s"}`
          : OP_ACTION_VERBS[op];

  const savableIds =
    op === "merge"
      ? mergeResult !== null &&
        (saveStates.get(mergeResult.stagedFileId) ?? "ready") === "ready"
        ? [mergeResult.stagedFileId]
        : []
      : (rows
          .flatMap((row) => row.outputs ?? [])
          .filter((output) => (saveStates.get(output.stagedFileId) ?? "ready") === "ready")
          .map((output) => output.stagedFileId));

  const queued: FileQueueItem[] =
    op === "merge"
      ? []
      : rows.map((row) => {
          const pageCount = pageCounts.get(row.path);
          return {
            id: row.id,
            path: row.path,
            name: row.name,
            status: row.status,
            format: pageCount !== undefined ? "PDF" : undefined,
            dimensions: pageCount !== undefined ? `${pageCount} page${pageCount === 1 ? "" : "s"}` : undefined,
            message: row.message,
            outputs: (row.outputs ?? []).map((output) => ({
              stagedFileId: output.stagedFileId,
              name: basenameOf(output.outputPath),
              label: output.label,
              saveState: saveStates.get(output.stagedFileId) ?? "ready",
            })),
          };
        });

  const options = (
    <div className="tool-options">
      <Select
        label="Operation"
        value={op}
        options={OP_SELECT_OPTIONS}
        onChange={(value) => setOp(value)}
        hint="Everything runs locally — files never leave this machine."
      />

      {op === "merge" ? (
        <>
          {mergeEntries.length > 0 ? (
            <ul className="file-queue" aria-label="Files to merge">
              {mergeEntries.map((path) => {
                const count = pageCounts.get(path);
                const name = basenameOf(path);
                return (
                  <li key={path} className="file-queue-row" title={path}>
                    <FileQuestion size={16} strokeWidth={1.5} aria-hidden="true" />
                    <span className="file-queue-cell">
                      <span className="file-name">{name}</span>
                      <span className="file-meta">
                        {count !== undefined
                          ? `${count} page${count === 1 ? "" : "s"}`
                          : "page count unknown until Rust reads it"}
                      </span>
                    </span>
                    <IconButton
                      label={`Move ${name} up`}
                      className="row-move-button"
                      onClick={() => handleMove(path, -1)}
                    >
                      <ArrowUp size={14} strokeWidth={1.75} aria-hidden="true" />
                    </IconButton>
                    <IconButton
                      label={`Move ${name} down`}
                      className="row-move-button"
                      onClick={() => handleMove(path, 1)}
                    >
                      <ArrowDown size={14} strokeWidth={1.75} aria-hidden="true" />
                    </IconButton>
                    <IconButton
                      label={`Remove ${name} from the merge list`}
                      className="row-remove-button"
                      onClick={() => handleRemoveMergeEntry(path)}
                    >
                      <X size={14} strokeWidth={1.75} aria-hidden="true" />
                    </IconButton>
                  </li>
                );
              })}
            </ul>
          ) : null}
          <div className="option-group">
            <div className="option-row">
              <label className="option-label option-label--toggle" htmlFor="pdf-skip-invalid">
                Skip files that cannot be read
                <input
                  id="pdf-skip-invalid"
                  type="checkbox"
                  checked={skipInvalidSoftly}
                  onChange={(e) => setSkipInvalidSoftly(e.target.checked)}
                  disabled={mergeBusy}
                />
              </label>
            </div>
            <span className="option-hint">
              Unchecked: one broken file stops the merge and lists every problem. Checked: broken
              files are left out — and listed, never dropped silently.
            </span>
          </div>

          {mergeFailure ? (
            <div className="option-group" role="alert">
              <span className="option-hint" style={{ color: "var(--text)" }}>
                Merge failed: {mergeFailure.message}
              </span>
              {mergeFailure.failures.map((failure) => (
                <span key={failure.path} className="option-hint">
                  {basenameOf(failure.path)} — {failure.message}
                </span>
              ))}
            </div>
          ) : null}

          {mergeResult ? (
            <div className="option-group">
              <div className="option-row">
                <span className="option-label">Merged document</span>
                <span>
                  {basenameOf(mergeResult.outputPath)} · {mergeResult.pageCount} page
                  {mergeResult.pageCount === 1 ? "" : "s"}
                </span>
                <Button
                  size="sm"
                  disabled={(saveStates.get(mergeResult.stagedFileId) ?? "ready") !== "ready"}
                  onClick={() => void saveMergedResult()}
                >
                  {(saveStates.get(mergeResult.stagedFileId) ?? "ready") === "saved"
                    ? "Saved"
                    : (saveStates.get(mergeResult.stagedFileId) ?? "ready") === "saving"
                      ? "Saving…"
                      : "Save merged PDF…"}
                </Button>
              </div>
              {(mergeResult.skipped ?? []).map((skipped) => (
                <span key={skipped.path} className="option-hint" role="status">
                  Skipped {basenameOf(skipped.path)} — {skipped.error.message}
                </span>
              ))}
            </div>
          ) : null}
        </>
      ) : null}

      {op === "split" ? (
        <>
          <label className="field">
            <span className="field-label">Page ranges</span>
            <span>
              <input
                className="input"
                type="text"
                value={rangesSpec}
                onChange={(e) => setRangesSpec(e.target.value)}
                placeholder="e.g. 1-3,5 or 2-"
                disabled={isRunning}
              />
            </span>
            <span className="field-hint">
              Commas separate ranges; `8-` runs to the end of each document.
            </span>
          </label>
          <Select
            label="Split into"
            value={splitMode}
            options={SPLIT_MODE_OPTIONS}
            onChange={(value) => setSplitMode(value)}
          />
        </>
      ) : null}

      {op === "extract" ? (
        <label className="field">
          <span className="field-label">Pages to extract</span>
          <span>
            <input
              className="input"
              type="text"
              value={pagesSpec}
              onChange={(e) => setPagesSpec(e.target.value)}
              placeholder="e.g. 1-3,5,8- (empty = every page)"
              disabled={isRunning}
            />
          </span>
          <span className="field-hint">
            One output PDF holding the selected pages in document order.
          </span>
        </label>
      ) : null}

      {op === "rotate" ? (
        <>
          <Select
            label="Rotation"
            value={String(rotateDegrees) as "90" | "180" | "270"}
            options={[
              { value: "90", label: "90° clockwise" },
              { value: "180", label: "180°" },
              { value: "270", label: "90° counter-clockwise (270°)" },
            ]}
            onChange={(value) => setRotateDegrees(Number(value) as 90 | 180 | 270)}
          />
          <label className="field">
            <span className="field-label">Pages</span>
            <span>
              <input
                className="input"
                type="text"
                value={pagesSpec}
                onChange={(e) => setPagesSpec(e.target.value)}
                placeholder="e.g. 1-3, 8 (empty = every page)"
                disabled={isRunning}
              />
            </span>
            <span className="field-hint">
              Rotation is set absolutely per page — turning 4×90° returns to the original.
            </span>
          </label>
        </>
      ) : null}

      {op === "reorder" ? (
        <label className="field">
          <span className="field-label">New page order</span>
          <span>
            <input
              className="input"
              type="text"
              value={orderSpec}
              onChange={(e) => setOrderSpec(e.target.value)}
              placeholder="e.g. 3,1,2,4 — or type reverse"
              disabled={isRunning}
            />
          </span>
          <span className="field-hint">
            Every page exactly once, in the new order. `reverse` flips the whole document.
          </span>
        </label>
      ) : null}
    </div>
  );

  const secondaryActions = (
    <>
      {openDestination !== null && !isRunning && !mergeBusy ? (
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
          onClick={() => void handleCancel()}
        >
          <X size={16} strokeWidth={1.75} aria-hidden="true" />
          Cancel
        </button>
      ) : null}
      {!isRunning && !mergeBusy && (rows.length > 0 || mergeEntries.length > 0 || mergeResult !== null) ? (
        <button
          type="button"
          className="action-button action-button--secondary"
          onClick={handleReset}
        >
          <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
          Clear
        </button>
      ) : null}
      {savableIds.length > 0 && !isRunning && !mergeBusy ? (
        <Button size="sm" onClick={() => void handleSaveAll()}>
          Save all ({savableIds.length})
        </Button>
      ) : null}
    </>
  );

  return (
    <ToolWorkspace
      dropLabel={op === "merge" ? "Add PDFs to merge" : "Add PDFs"}
      formatHint="PDF"
      multiple
      onFiles={handleFiles}
      onBrowse={pickPdfFiles}
      queue={queued}
      onSave={op === "merge" ? undefined : saveBatchOutput}
      onRemove={op === "merge" ? undefined : handleRemovePath}
      options={options}
      actionLabel={actionLabel}
      onAction={op === "merge" ? () => void handleMerge() : () => void handleRun()}
      actionDisabled={op === "merge" ? mergeBusy || !canMerge : !canRunBatch}
      secondaryActions={secondaryActions}
    />
  );
}
