import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { FolderOpen, RefreshCw, X } from "lucide-react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Button } from "../../../components/ui/Button";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import type { FileQueueItem, SaveState } from "../../../components/ui/FileQueue";
import { useToast } from "../../../components/feedback/Toast";
import { createQueueStore, type QueueStore } from "../../../shared/queue/store";
import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickDirectory,
  pickDocumentDestination,
  pickOfficeFiles,
  pickPdfFiles,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const BATCH_COMMAND = "docs_batch_files";
const BATCH_CANCEL_COMMAND = "docs_cancel";
const DOCS_PROGRESS_EVENT = "omnitools://docs-progress";
const ENGINE_INFO_COMMAND = "docs_engine_info";
const PDF_INFO_COMMAND = "pdf_info";
/** Shared staged-output save flow (one staging manager serves every tool). */
const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const DISCARD_COMMAND = "discard_staged";

export type DocsToolOp = "office-to-pdf" | "pdf-to-word";

const OFFICE_EXTENSIONS = new Set([
  "doc",
  "docx",
  "xls",
  "xlsx",
  "ppt",
  "pptx",
  "odt",
  "ods",
  "odp",
  "rtf",
  "txt",
  "html",
  "htm",
]);

/** Human document-kind label shown under office file names. */
const OFFICE_KIND_LABELS: Record<string, string> = {
  doc: "Word document",
  docx: "Word document",
  xls: "Excel workbook",
  xlsx: "Excel workbook",
  ppt: "PowerPoint presentation",
  pptx: "PowerPoint presentation",
  odt: "OpenDocument text",
  ods: "OpenDocument spreadsheet",
  odp: "OpenDocument presentation",
  rtf: "Rich Text document",
  txt: "Text file",
  html: "HTML document",
  htm: "HTML document",
};

interface DocsToolConfig {
  dropLabel: string;
  formatHint: string;
  pickFiles: () => Promise<string[] | null>;
  /** Explicit refused-formats copy for the toast; names only valid types. */
  rejectedMessage: string;
  caveat: string;
}

const CONFIG: Record<DocsToolOp, DocsToolConfig> = {
  "office-to-pdf": {
    dropLabel: "Add office documents",
    formatHint: "Word · Excel · PowerPoint · ODF · RTF · TXT · HTML",
    pickFiles: pickOfficeFiles,
    rejectedMessage: "only Word, Excel, PowerPoint, ODF, RTF, TXT and HTML documents can be added",
    caveat:
      "Uses the LibreOffice installed on this machine. Fonts available locally are used; complex layouts may shift slightly — normal for office-to-PDF conversion. Nothing is uploaded.",
  },
  "pdf-to-word": {
    dropLabel: "Add PDFs to convert",
    formatHint: "PDF (text-based documents)",
    pickFiles: pickPdfFiles,
    rejectedMessage: "only PDF files can be added",
    caveat:
      "Text-based PDFs only. Layout reconstruction is best-effort: tables, columns and floating objects may shift. Scanned or image-only PDFs are refused with OCR guidance — OmniTools never OCRs silently.",
  },
};

/** Wire shape of `docs_engine_info` (Rust `DocEngineInfo`). */
interface EngineInfoWire {
  available: boolean;
  path?: string;
  version?: string;
  message?: string;
}

function parseEngineInfo(value: unknown): EngineInfoWire {
  if (typeof value === "object" && value !== null) {
    const wire = value as {
      available?: unknown;
      path?: unknown;
      version?: unknown;
      message?: unknown;
    };
    if (typeof wire.available === "boolean") {
      return {
        available: wire.available,
        path: typeof wire.path === "string" ? wire.path : undefined,
        version: typeof wire.version === "string" ? wire.version : undefined,
        message: typeof wire.message === "string" ? wire.message : undefined,
      };
    }
  }
  return {
    available: false,
    message: "The LibreOffice check returned an unexpected response.",
  };
}

let fallbackJobCounter = 0;

function makeDocsJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `docs-job-${Date.now()}-${fallbackJobCounter}`;
}

/** One module-level store per direction, created once per app session. */
const docsQueueStores: Record<DocsToolOp, QueueStore | null> = {
  "office-to-pdf": null,
  "pdf-to-word": null,
};

function loadDocsQueueStore(op: DocsToolOp): QueueStore {
  const existing = docsQueueStores[op];
  if (existing !== null) return existing;
  const store = createQueueStore({
    invoke: tauriInvokeAdapter,
    listen: tauriListenAdapter,
    makeJobId: makeDocsJobId,
    command: BATCH_COMMAND,
    cancelCommand: BATCH_CANCEL_COMMAND,
    progressEvent: DOCS_PROGRESS_EVENT,
  });
  docsQueueStores[op] = store;
  return store;
}

/** Test hook: clears module stores so tests start from empty state. */
export function __resetDocsQueueStoreForTests(): void {
  docsQueueStores["office-to-pdf"] = null;
  docsQueueStores["pdf-to-word"] = null;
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

function extensionOf(path: string): string {
  const name = basenameOf(path);
  const dot = name.lastIndexOf(".");
  return dot === -1 ? "" : name.slice(dot + 1).toLowerCase();
}

function splitAllowed(
  paths: readonly string[],
  allowedExtensions: ReadonlySet<string>,
): { allowed: string[]; rejected: string[] } {
  const allowed: string[] = [];
  const rejected: string[] = [];
  for (const path of paths) {
    if (allowedExtensions.has(extensionOf(path))) {
      allowed.push(path);
    } else {
      rejected.push(path);
    }
  }
  return { allowed, rejected };
}

export function DocsConvertPage({ op }: { op: DocsToolOp }) {
  const config = CONFIG[op];
  const toast = useToast();
  const store = useMemo(() => loadDocsQueueStore(op), [op]);

  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(new Map());
  const [openDestination, setOpenDestination] = useState<string | null>(null);

  // Engine availability is real data from Rust, never assumed.
  const [engineInfo, setEngineInfo] = useState<EngineInfoWire | null>(null);
  const [engineCheck, setEngineCheck] = useState(0);

  // Real page counts for PDF → Word inputs (same `pdf_info` reader as M6).
  const [pageCounts, setPageCounts] = useState<Map<string, number>>(new Map());
  const infoRequests = useRef(new Set<string>());

  useEffect(() => {
    return store.subscribe(() => setSnapshot(store.getState()));
  }, [store]);

  useEffect(() => {
    let active = true;
    void tauriInvokeAdapter(ENGINE_INFO_COMMAND)
      .then((value) => {
        if (active) setEngineInfo(parseEngineInfo(value));
      })
      .catch((error: unknown) => {
        if (!active) return;
        const toolError = parseToolError(error);
        setEngineInfo({
          available: false,
          message:
            toolError.message ||
            "Could not check for a LibreOffice installation on this machine.",
        });
      });
    return () => {
      active = false;
    };
  }, [engineCheck]);

  const { rows, phase } = snapshot;
  const isRunning = phase === "running";
  const pendingCount = rows.filter((row) => row.status === "idle").length;
  const engineReady = engineInfo?.available === true;

  const recheckEngine = useCallback(() => {
    setEngineInfo(null);
    setEngineCheck((current) => current + 1);
  }, []);

  // Read honest PDF page counts for PDF → Word rows not yet read.
  useEffect(() => {
    if (op !== "pdf-to-word") return;
    const candidates = rows
      .filter((row) => row.status !== "canceled" && row.status !== "error")
      .map((row) => row.path);
    for (const path of candidates) {
      if (infoRequests.current.has(path)) continue;
      infoRequests.current.add(path);
      void tauriInvokeAdapter(PDF_INFO_COMMAND, { path })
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
  }, [op, rows]);

  const handleFiles = useCallback(
    (paths: string[]) => {
      const allowedExtensions = op === "office-to-pdf" ? OFFICE_EXTENSIONS : new Set(["pdf"]);
      const { allowed, rejected } = splitAllowed(paths, allowedExtensions);
      if (rejected.length > 0) {
        const names = rejected.map(basenameOf);
        const shown = names.slice(0, 3).join(", ");
        const more = names.length > 3 ? ` and ${names.length - 3} more` : "";
        toast(`Not allowed: ${shown}${more} — ${config.rejectedMessage}.`, "error");
      }
      if (allowed.length > 0) store.addPaths(allowed);
    },
    [config.rejectedMessage, op, store, toast],
  );

  const stagedIdsOfBatch = useCallback(() => {
    const ids: string[] = [];
    for (const row of store.getState().rows) {
      for (const output of row.outputs ?? []) ids.push(output.stagedFileId);
    }
    return ids;
  }, [store]);

  const handleReset = useCallback(() => {
    const ids = stagedIdsOfBatch();
    store.reset();
    setSaveStates(new Map());
    setOpenDestination(null);
    setPageCounts(new Map());
    infoRequests.current.clear();
    if (ids.length > 0) {
      void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: ids }).catch(() => {
        // Best-effort housekeeping; TempDir purges on exit anyway.
      });
    }
  }, [stagedIdsOfBatch, store]);

  const handleRemovePath = useCallback(
    (path: string) => {
      const row = store.getState().rows.find((item) => item.path === path);
      store.removePath(path);
      const ids: string[] = [];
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

  const handleCancel = useCallback(async () => {
    await store.cancel();
  }, [store]);

  const handleRun = useCallback(async () => {
    try {
      await store.run({ op });
      const totals = store.getState().totals;
      const failed = totals.failed + totals.canceled;
      if (failed > 0) {
        toast(
          `Conversion finished with problems — ${failed} file${failed === 1 ? "" : "s"} need attention. See the queue for reasons.`,
          "error",
        );
      } else {
        toast(
          `Converted ${totals.done} file${totals.done === 1 ? "" : "s"} locally.`,
          "success",
        );
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`Conversion failed: ${toolError.message || "unknown error"}`, "error");
    }
  }, [op, store, toast]);

  // ---------- saving ----------

  const suggestedNameFor = useCallback(
    (stagedFileId: string): string => {
      for (const row of store.getState().rows) {
        for (const output of row.outputs ?? []) {
          if (output.stagedFileId === stagedFileId) {
            return basenameOf(output.outputPath);
          }
        }
      }
      return op === "office-to-pdf" ? "document.pdf" : "document.docx";
    },
    [op, store],
  );

  const saveOutput = useCallback(
    async (stagedFileId: string) => {
      setSaveStates((current) => new Map(current).set(stagedFileId, "saving"));
      const destination = await pickDocumentDestination(suggestedNameFor(stagedFileId));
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
    [suggestedNameFor, toast],
  );

  const handleSaveAll = useCallback(async () => {
    const ids: string[] = [];
    for (const row of store.getState().rows) {
      for (const output of row.outputs ?? []) {
        if ((saveStates.get(output.stagedFileId) ?? "ready") === "ready") {
          ids.push(output.stagedFileId);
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
  }, [saveStates, store, toast]);

  const handleOpenLocation = useCallback(async () => {
    if (openDestination === null) return;
    try {
      await openPath(openDestination);
    } catch {
      toast("Could not open the output location.", "error");
    }
  }, [openDestination, toast]);

  // ---------- derived render state ----------

  const actionLabel = isRunning
    ? "Converting…"
    : pendingCount > 0
      ? `Convert ${pendingCount} file${pendingCount === 1 ? "" : "s"}`
      : "Convert";

  const savableIds = rows
    .flatMap((row) => row.outputs ?? [])
    .filter((output) => (saveStates.get(output.stagedFileId) ?? "ready") === "ready")
    .map((output) => output.stagedFileId);

  const queued: FileQueueItem[] = rows.map((row) => {
    const extension = extensionOf(row.path);
    const pageCount = pageCounts.get(row.path);
    return {
      id: row.id,
      path: row.path,
      name: row.name,
      status: row.status,
      format: extension !== "" ? extension.toUpperCase() : undefined,
      dimensions:
        op === "pdf-to-word"
          ? pageCount !== undefined
            ? `${pageCount} page${pageCount === 1 ? "" : "s"}`
            : undefined
          : (OFFICE_KIND_LABELS[extension] ?? "Document"),
      message: row.message,
      outputs: (row.outputs ?? []).map((output) => ({
        stagedFileId: output.stagedFileId,
        name: basenameOf(output.outputPath),
        label: output.label,
        saveState: saveStates.get(output.stagedFileId) ?? "ready",
      })),
    };
  });

  const engineBlock =
    engineInfo === null ? (
      <span className="option-hint" role="status">
        Checking for a local LibreOffice installation…
      </span>
    ) : engineInfo.available ? (
      <div className="option-group">
        <span className="option-label">Conversion engine</span>
        <span className="option-hint" title={engineInfo.path}>
          {engineInfo.version ?? "LibreOffice"} — installed on this machine. Files never leave it.
        </span>
      </div>
    ) : (
      <div className="option-group" role="alert">
        <span className="option-label">LibreOffice not found</span>
        <span className="option-hint">
          {engineInfo.message ??
            "Office conversion needs a local LibreOffice installation. Install it, then check again."}
        </span>
        <span>
          <Button size="sm" onClick={recheckEngine}>
            Check again
          </Button>
        </span>
      </div>
    );

  const options = (
    <div className="tool-options">
      {engineBlock}
      <div className="option-group">
        <span className="option-label">Conversion notes</span>
        <span className="option-hint">{config.caveat}</span>
      </div>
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
          onClick={() => void handleCancel()}
        >
          <X size={16} strokeWidth={1.75} aria-hidden="true" />
          Cancel
        </button>
      ) : null}
      {!isRunning && rows.length > 0 ? (
        <button
          type="button"
          className="action-button action-button--secondary"
          onClick={handleReset}
        >
          <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
          Clear
        </button>
      ) : null}
      {savableIds.length > 0 && !isRunning ? (
        <Button size="sm" onClick={() => void handleSaveAll()}>
          Save all ({savableIds.length})
        </Button>
      ) : null}
    </>
  );

  return (
    <ToolWorkspace
      dropLabel={config.dropLabel}
      formatHint={config.formatHint}
      multiple
      onFiles={handleFiles}
      onBrowse={config.pickFiles}
      queue={queued}
      onSave={saveOutput}
      onRemove={handleRemovePath}
      options={options}
      actionLabel={actionLabel}
      onAction={() => void handleRun()}
      actionDisabled={!engineReady || isRunning || pendingCount === 0}
      secondaryActions={secondaryActions}
    />
  );
}
