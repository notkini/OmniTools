import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { FolderOpen, RefreshCw, X } from "lucide-react";
import { openPath } from "@tauri-apps/plugin-opener";
import { Button } from "../../../components/ui/Button";
import { Select } from "../../../components/ui/Select";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import type { FileQueueItem, SaveState } from "../../../components/ui/FileQueue";
import { useToast } from "../../../components/feedback/Toast";
import { createQueueStore, type QueueStore } from "../../../shared/queue/store";
import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickDirectory,
  pickDocumentDestination,
  pickImageStamp,
  pickPdfFiles,
} from "../../../shared/fs/invoke";
import { parseToolError } from "../../../shared/fs/errors";

const BATCH_COMMAND = "pdf_batch_files";
const BATCH_CANCEL_COMMAND = "pdf_cancel";
const PDF_PROGRESS_EVENT = "omnitools://pdf-progress";
const METADATA_COMMAND = "pdf_read_metadata";
/** Shared staged-output save flow (one staging manager serves every tool). */
const SAVE_COMMAND = "save_converted";
const SAVE_ALL_COMMAND = "save_all_converted";
const DISCARD_COMMAND = "discard_staged";

type PdfAdvancedOp =
  | "metadata"
  | "convert"
  | "protect"
  | "unlock"
  | "page_numbers"
  | "watermark"
  | "compress"
  | "repair";

const OP_SELECT_OPTIONS = [
  { value: "metadata", label: "Metadata — inspect and edit document info" },
  { value: "convert", label: "Convert — extract text or HTML (never OCR)" },
  { value: "protect", label: "Password Protect — AES-256 (PDF 2.0)" },
  { value: "unlock", label: "Unlock — authorized decryption" },
  { value: "page_numbers", label: "Page Numbers — stamp visual numbers" },
  { value: "watermark", label: "Watermark — text or image stamp" },
  { value: "compress", label: "Compress — structural optimization only" },
  { value: "repair", label: "Repair — experimental, copy-first" },
] as const satisfies ReadonlyArray<{ value: PdfAdvancedOp; label: string }>;

const OP_ACTION_VERBS: Record<PdfAdvancedOp, string> = {
  metadata: "Edit metadata",
  convert: "Convert",
  protect: "Protect",
  unlock: "Unlock",
  page_numbers: "Number",
  watermark: "Watermark",
  compress: "Compress",
  repair: "Repair",
};

type StampAnchorWire =
  | "top_left"
  | "top_center"
  | "top_right"
  | "middle_left"
  | "center"
  | "middle_right"
  | "bottom_left"
  | "bottom_center"
  | "bottom_right";

const ANCHOR_OPTIONS: readonly { value: StampAnchorWire; label: string }[] = [
  { value: "top_left", label: "Top left" },
  { value: "top_center", label: "Top center" },
  { value: "top_right", label: "Top right" },
  { value: "middle_left", label: "Middle left" },
  { value: "center", label: "Center" },
  { value: "middle_right", label: "Middle right" },
  { value: "bottom_left", label: "Bottom left" },
  { value: "bottom_center", label: "Bottom center" },
  { value: "bottom_right", label: "Bottom right" },
];

const WATERMARK_COLORS = ["black", "dark_gray", "red"] as const;
type WatermarkColorWire = (typeof WATERMARK_COLORS)[number];

let fallbackJobCounter = 0;

function makePdfAdvancedJobId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  fallbackJobCounter += 1;
  return `pdf-advanced-job-${Date.now()}-${fallbackJobCounter}`;
}

/** Page-scoped store, created once per app session — same pattern as the
 * other PDF tool. Job ids are unique per run, so sharing Rust's progress
 * event channel with pdf-essentials stays collision-free. */
let pdfAdvancedQueueStore: QueueStore | null = null;
function loadPdfAdvancedQueueStore(): QueueStore {
  if (pdfAdvancedQueueStore === null) {
    pdfAdvancedQueueStore = createQueueStore({
      invoke: tauriInvokeAdapter,
      listen: tauriListenAdapter,
      makeJobId: makePdfAdvancedJobId,
      command: BATCH_COMMAND,
      cancelCommand: BATCH_CANCEL_COMMAND,
      progressEvent: PDF_PROGRESS_EVENT,
    });
  }
  return pdfAdvancedQueueStore;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetPdfAdvancedQueueStoreForTests(): void {
  pdfAdvancedQueueStore = null;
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

/** Wire shape of `pdf_read_metadata` (Rust `PdfMetadataView`, camelCase). */
interface PdfMetadataWire {
  pageCount: number;
  encrypted: boolean;
  version: string;
  title: string | null;
  author: string | null;
  subject: string | null;
  keywords: string | null;
  creator: string | null;
  producer: string | null;
  creationDate: string | null;
  modificationDate: string | null;
}

/** One editable Info-dictionary field. Empty string = leave unchanged. */
interface MetadataEditFields {
  title: string;
  author: string;
  subject: string;
  keywords: string;
  creator: string;
  producer: string;
  creationDate: string;
  modificationDate: string;
}

const EMPTY_METADATA_EDIT: MetadataEditFields = {
  title: "",
  author: "",
  subject: "",
  keywords: "",
  creator: "",
  producer: "",
  creationDate: "",
  modificationDate: "",
};

/** Light client-side gate on PDF date syntax; Rust validates fully (leap
 * years, ranges) and reports honest per-file errors when it still rejects. */
function pdfDateLocallyInvalid(value: string): boolean {
  const body = value.replace(/^D:/, "");
  if (!/^\d{4}(\d{2}(\d{2}(\d{2}(\d{2})?)?)?)?(Z|[+-]\d{2}('?\d{2}'?)?)?$/.test(body)) {
    return true;
  }
  const core = body.match(/^\d+/)?.[0] ?? "";
  if (core.length >= 6 && Number(core.slice(4, 6)) > 12) return true;
  if (core.length >= 8 && Number(core.slice(6, 8)) > 31) return true;
  if (core.length >= 12 && Number(core.slice(10, 12)) > 23) return true;
  return false;
}

/** Parses one integer settings field, or returns an honest error message. */
function parseIntegerField(
  raw: string,
  label: string,
  min: number,
  max: number,
): number | string {
  const trimmed = raw.trim();
  if (!/^-?\d+$/.test(trimmed)) {
    return `${label} must be a whole number.`;
  }
  const value = Number(trimmed);
  if (value < min || value > max) {
    return `${label} must be between ${min} and ${max}.`;
  }
  return value;
}

export default function PdfAdvancedPage() {
  const toast = useToast();
  const store = useMemo(() => loadPdfAdvancedQueueStore(), []);
  const [op, setOp] = useState<PdfAdvancedOp>("metadata");

  const [snapshot, setSnapshot] = useState(() => store.getState());
  const [saveStates, setSaveStates] = useState<Map<string, SaveState>>(new Map());
  const [openDestination, setOpenDestination] = useState<string | null>(null);

  // Metadata: read-only inspection + one edit form applied to every file.
  const [metadataByPath, setMetadataByPath] = useState<Map<string, PdfMetadataWire>>(
    new Map(),
  );
  const [metadataEdit, setMetadataEdit] = useState<MetadataEditFields>(EMPTY_METADATA_EDIT);

  // Convert.
  const [convertFormat, setConvertFormat] = useState<"text" | "html">("text");

  // Protect. Passwords live only in component state and the invoke payload.
  const [protectPassword, setProtectPassword] = useState("");
  const [protectConfirm, setProtectConfirm] = useState("");
  const [protectOwnerPassword, setProtectOwnerPassword] = useState("");
  const [allowPrint, setAllowPrint] = useState(true);
  const [allowCopy, setAllowCopy] = useState(true);
  const [allowModify, setAllowModify] = useState(false);

  // Unlock.
  const [unlockPassword, setUnlockPassword] = useState("");

  // Page numbers.
  const [pageNumbersFormat, setPageNumbersFormat] = useState("{n}");
  const [pageNumbersStart, setPageNumbersStart] = useState("1");
  const [pageNumbersFontSize, setPageNumbersFontSize] = useState("11");
  const [pageNumbersPosition, setPageNumbersPosition] = useState<StampAnchorWire>("bottom_center");
  const [pageNumbersMargin, setPageNumbersMargin] = useState("24");

  // Watermark.
  const [watermarkKind, setWatermarkKind] = useState<"text" | "image">("text");
  const [watermarkText, setWatermarkText] = useState("");
  const [watermarkImagePath, setWatermarkImagePath] = useState("");
  const [watermarkColor, setWatermarkColor] = useState<WatermarkColorWire>("dark_gray");
  const [watermarkFontSize, setWatermarkFontSize] = useState("48");
  const [watermarkScale, setWatermarkScale] = useState("50");
  const [watermarkOpacity, setWatermarkOpacity] = useState("50");
  const [watermarkRotation, setWatermarkRotation] = useState("45");
  const [watermarkPosition, setWatermarkPosition] = useState<StampAnchorWire>("center");
  const [watermarkMargin, setWatermarkMargin] = useState("0");

  useEffect(() => {
    return store.subscribe(() => setSnapshot(store.getState()));
  }, [store]);

  // Metadata inspector: read honest metadata for every queued file once.
  const metadataRequests = useRef(new Set<string>());
  useEffect(() => {
    if (op !== "metadata") return;
    const candidates = snapshot.rows
      .filter((row) => row.status !== "canceled" && row.status !== "error")
      .map((row) => row.path);
    const toFetch = candidates.filter((path) => !metadataRequests.current.has(path));
    for (const path of toFetch) {
      metadataRequests.current.add(path);
      void tauriInvokeAdapter(METADATA_COMMAND, { path })
        .then((result) => {
          if (
            typeof result === "object" &&
            result !== null &&
            typeof (result as { pageCount?: unknown }).pageCount === "number"
          ) {
            setMetadataByPath((current) => new Map(current).set(path, result as PdfMetadataWire));
          }
        })
        .catch(() => {
          // Unreadable (corrupt/encrypted beyond metadata) — stays absent and
          // the inspector says so. No fabricated fields.
        });
    }
  }, [op, snapshot.rows]);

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
      if (allowed.length > 0) {
        store.addPaths(allowed);
      }
    },
    [store, toast],
  );

  const stagedIdsOfBatch = useCallback(() => {
    const ids: string[] = [];
    for (const row of store.getState().rows) {
      if (row.stagedFileId) ids.push(row.stagedFileId);
      for (const output of row.outputs ?? []) ids.push(output.stagedFileId);
    }
    return ids;
  }, [store]);

  const handleReset = useCallback(() => {
    const ids = stagedIdsOfBatch();
    store.reset();
    setSaveStates(new Map());
    if (ids.length > 0) {
      void tauriInvokeAdapter(DISCARD_COMMAND, { stagedFileIds: ids }).catch(() => {
        // Best-effort housekeeping; TempDir purges on exit anyway.
      });
    }
    metadataRequests.current.clear();
    setMetadataByPath(new Map());
    setOpenDestination(null);
  }, [store, stagedIdsOfBatch]);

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

  // ---------- wire construction + validation (honest, per operation) ----------

  const buildOpArg = useCallback((): Record<string, unknown> | string => {
    switch (op) {
      case "metadata": {
        const fields = metadataEdit;
        const wire: Record<string, unknown> = { op: "metadata" };
        if (fields.title.trim() !== "") wire.title = fields.title;
        if (fields.author.trim() !== "") wire.author = fields.author;
        if (fields.subject.trim() !== "") wire.subject = fields.subject;
        if (fields.keywords.trim() !== "") wire.keywords = fields.keywords;
        if (fields.creator.trim() !== "") wire.creator = fields.creator;
        if (fields.producer.trim() !== "") wire.producer = fields.producer;
        if (fields.creationDate.trim() !== "") wire.creationDate = fields.creationDate.trim();
        if (fields.modificationDate.trim() !== "") {
          wire.modificationDate = fields.modificationDate.trim();
        }
        return wire;
      }
      case "convert":
        return { op: "convert", format: convertFormat };
      case "protect":
        return {
          op: "protect",
          options: {
            password: protectPassword,
            ownerPassword: protectOwnerPassword,
            allowPrint,
            allowCopy,
            allowModify,
          },
        };
      case "unlock":
        return { op: "unlock", password: unlockPassword };
      case "page_numbers":
        return {
          op: "page_numbers",
          format: pageNumbersFormat,
          start: pageNumbersStart.trim() === "" ? 1 : parseIntegerField(pageNumbersStart, "Start number", 1, 99_999),
          fontSize: parseIntegerField(pageNumbersFontSize, "Font size", 6, 200),
          position: pageNumbersPosition,
          marginPt: parseIntegerField(pageNumbersMargin, "Margin", 0, 300),
        };
      case "watermark":
        return {
          op: "watermark",
          kind: watermarkKind,
          text: watermarkText,
          imagePath: watermarkImagePath,
          color: watermarkColor,
          fontSize: parseIntegerField(watermarkFontSize, "Font size", 6, 200),
          scalePercent: parseIntegerField(watermarkScale, "Scale", 5, 300),
          opacityPercent: parseIntegerField(watermarkOpacity, "Opacity", 0, 100),
          rotationDegrees: parseIntegerField(watermarkRotation, "Rotation", -180, 180),
          position: watermarkPosition,
          marginPt: parseIntegerField(watermarkMargin, "Margin", 0, 300),
        };
      case "compress":
        return { op: "compress" };
      case "repair":
        return { op: "repair" };
    }
  }, [
    op,
    metadataEdit,
    convertFormat,
    protectPassword,
    protectOwnerPassword,
    allowPrint,
    allowCopy,
    allowModify,
    unlockPassword,
    pageNumbersFormat,
    pageNumbersStart,
    pageNumbersFontSize,
    pageNumbersPosition,
    pageNumbersMargin,
    watermarkKind,
    watermarkText,
    watermarkImagePath,
    watermarkColor,
    watermarkFontSize,
    watermarkScale,
    watermarkOpacity,
    watermarkRotation,
    watermarkPosition,
    watermarkMargin,
  ]);

  /** Operation-specific pre-flight checks; returns the blocking message. */
  const preflightProblem = useCallback((): string | null => {
    if (op === "metadata") {
      const values = Object.values(metadataEdit);
      if (values.every((value) => value.trim() === "")) {
        return "Fill in at least one metadata field — empty means nothing to change.";
      }
      const creation = metadataEdit.creationDate.trim();
      if (creation !== "" && pdfDateLocallyInvalid(creation)) {
        return "Creation date is not a PDF date (D:YYYYMMDD[HHmmSS][±HH'mm']).";
      }
      const modification = metadataEdit.modificationDate.trim();
      if (modification !== "" && pdfDateLocallyInvalid(modification)) {
        return "Modification date is not a PDF date (D:YYYYMMDD[HHmmSS][±HH'mm']).";
      }
      return null;
    }
    if (op === "protect") {
      if (protectPassword === "") {
        return "Enter an open (user) password first — empty passwords cannot protect a file.";
      }
      if (protectPassword !== protectConfirm) {
        return "The two passwords do not match — check both fields.";
      }
      return null;
    }
    if (op === "unlock") {
      if (unlockPassword === "") {
        return "Enter the document's password first — OmniTools never guesses or cracks passwords.";
      }
      return null;
    }
    if (op === "page_numbers") {
      if (!pageNumbersFormat.includes("{n}")) {
        return 'The format must contain the {n} token — that is the actual page number.';
      }
      if (typeof buildOpArg() !== "object") {
        const error = buildOpArg() as string;
        return undefined === error ? "Invalid page-number settings." : error;
      }
      return null;
    }
    if (op === "watermark") {
      if (watermarkKind === "text" && watermarkText.trim() === "") {
        return "Enter the watermark text first (or switch the stamp to an image).";
      }
      if (watermarkKind === "image") {
        if (watermarkImagePath === "") {
          return "Choose a PNG or JPEG stamp image first (or switch the stamp to text).";
        }
        if (!/\.(png|jpe?g)$/i.test(basenameOf(watermarkImagePath))) {
          return "Only PNG and JPEG images can be embedded as PDF watermarks.";
        }
        if (typeof buildOpArg() !== "object") {
          const error = buildOpArg() as string;
          return undefined === error ? "Invalid watermark settings." : error;
        }
      }
      return null;
    }
    return null;
  }, [
    op,
    metadataEdit,
    protectPassword,
    protectConfirm,
    unlockPassword,
    pageNumbersFormat,
    watermarkKind,
    watermarkText,
    watermarkImagePath,
    buildOpArg,
  ]);

  const canRunBatch = rows.length > 0 && pendingCount > 0 && !isRunning;

  const handleRun = useCallback(async () => {
    const problem = preflightProblem();
    if (problem !== null) {
      toast(problem, "error");
      return;
    }
    const opArg = buildOpArg();
    if (typeof opArg !== "object") {
      // Unsafe numeric fields surface here with their honest message.
      toast(opArg, "error");
      return;
    }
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
        toast(
          `${OP_ACTION_VERBS[op]} processed ${totals.done} file${totals.done === 1 ? "" : "s"}.`,
          "success",
        );
      }
    } catch (error) {
      const toolError = parseToolError(error);
      toast(`${OP_ACTION_VERBS[op]} failed: ${toolError.message || "unknown error"}`, "error");
    }
  }, [buildOpArg, op, preflightProblem, store, toast]);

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
      const destination = await pickDocumentDestination(suggestedName);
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

  const handleChooseStampImage = useCallback(async () => {
    const picked = await pickImageStamp();
    if (picked === null) return;
    if (!/\.(png|jpe?g)$/i.test(basenameOf(picked))) {
      toast("Only PNG and JPEG images can be embedded as PDF watermarks.", "error");
      return;
    }
    setWatermarkImagePath(picked);
  }, [toast]);

  // ---------- derived render state ----------

  const actionLabel = isRunning
    ? `${OP_ACTION_VERBS[op]}ing…`
    : pendingCount > 0
      ? `${OP_ACTION_VERBS[op]} — ${pendingCount} file${pendingCount === 1 ? "" : "s"}`
      : OP_ACTION_VERBS[op];

  const savableIds = rows
    .flatMap((row) => row.outputs ?? [])
    .filter((output) => (saveStates.get(output.stagedFileId) ?? "ready") === "ready")
    .map((output) => output.stagedFileId);

  const queued: FileQueueItem[] = rows.map((row) => {
    return {
      id: row.id,
      path: row.path,
      name: row.name,
      status: row.status,
      message: row.message,
      outputs: (row.outputs ?? []).map((output) => ({
        stagedFileId: output.stagedFileId,
        name: basenameOf(output.outputPath),
        label: output.label,
        saveState: saveStates.get(output.stagedFileId) ?? "ready",
      })),
    };
  });

  const metadataInspector =
    op === "metadata" ? (
      <div className="option-group" aria-label="Metadata inspector">
        {rows.length === 0 ? (
          <span className="option-hint">Add a PDF to inspect its document information.</span>
        ) : (
          rows.map((row) => {
            const meta = metadataByPath.get(row.path);
            const name = basenameOf(row.path);
            if (meta === undefined) {
              return (
                <span key={row.path} className="option-hint">
                  {name} — informational metadata not readable yet.
                </span>
              );
            }
            return (
              <span key={row.path} className="option-hint" title={row.path}>
                {name} · {meta.pageCount} page{meta.pageCount === 1 ? "" : "s"} · version{" "}
                {meta.version}
                {meta.encrypted ? " · password-protected" : ""}
                {meta.title !== null ? ` · title: ${meta.title}` : ""}
              </span>
            );
          })
        )}
      </div>
    ) : null;

  const metadataEditFields = op === "metadata" ? (
    <>
      <label className="field">
        <span className="field-label">Title</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.title}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, title: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Author</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.author}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, author: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Subject</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.subject}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, subject: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Keywords</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.keywords}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, keywords: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Creator</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.creator}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, creator: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Producer</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.producer}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, producer: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Creation date</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.creationDate}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, creationDate: e.target.value })}
            placeholder="e.g. D:20260109 or D:20260109123456+02'00'"
            disabled={isRunning}
          />
        </span>
        <span className="field-hint">
          PDF date format: D:YYYYMMDD[HHmmSS][±HH'mm'] or Z for UTC. Rust validates fully
          (including leap years) and reports real errors otherwise.
        </span>
      </label>
      <label className="field">
        <span className="field-label">Modification date</span>
        <span>
          <input
            className="input"
            type="text"
            value={metadataEdit.modificationDate}
            onChange={(e) => setMetadataEdit({ ...metadataEdit, modificationDate: e.target.value })}
            placeholder="unchanged"
            disabled={isRunning}
          />
        </span>
      </label>
      <span className="field-hint">
        Empty fields are left untouched; filled fields replace the value in every queued file.
      </span>
    </>
  ) : null;

  const convertOptions = op === "convert" ? (
    <Select
      label="Output format"
      value={convertFormat}
      options={[
        { value: "text", label: "Plain text (.txt)" },
        { value: "html", label: "HTML (.html)" },
      ]}
      onChange={(value) => setConvertFormat(value)}
      hint="The document's native text layer only. Pages without text (scans) are
      marked in the output — OmniTools does not perform OCR."
    />
  ) : null;

  const protectOptions = op === "protect" ? (
    <>
      <label className="field">
        <span className="field-label">Open password (user)</span>
        <span>
          <input
            className="input"
            type="password"
            value={protectPassword}
            onChange={(e) => setProtectPassword(e.target.value)}
            autoComplete="new-password"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Confirm open password</span>
        <span>
          <input
            className="input"
            type="password"
            value={protectConfirm}
            onChange={(e) => setProtectConfirm(e.target.value)}
            autoComplete="new-password"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Owner password (optional — restricts permissions)</span>
        <span>
          <input
            className="input"
            type="password"
            value={protectOwnerPassword}
            onChange={(e) => setProtectOwnerPassword(e.target.value)}
            autoComplete="new-password"
            disabled={isRunning}
          />
        </span>
        <span className="field-hint">
          Empty falls back to the open password (PDF 2.0 behaviour), so the restrictions
          cannot be bypassed with an empty owner submission.
        </span>
      </label>
      <div className="option-group">
        <div className="option-row">
          <label className="option-label option-label--toggle" htmlFor="protect-print">
            Allow printing
            <input
              id="protect-print"
              type="checkbox"
              checked={allowPrint}
              onChange={(e) => setAllowPrint(e.target.checked)}
              disabled={isRunning}
            />
          </label>
        </div>
        <div className="option-row">
          <label className="option-label option-label--toggle" htmlFor="protect-copy">
            Allow text copy
            <input
              id="protect-copy"
              type="checkbox"
              checked={allowCopy}
              onChange={(e) => setAllowCopy(e.target.checked)}
              disabled={isRunning}
            />
          </label>
        </div>
        <div className="option-row">
          <label className="option-label option-label--toggle" htmlFor="protect-modify">
            Allow modification
            <input
              id="protect-modify"
              type="checkbox"
              checked={allowModify}
              onChange={(e) => setAllowModify(e.target.checked)}
              disabled={isRunning}
            />
          </label>
        </div>
      </div>
      <span className="field-hint">
        Encrypts with AES-256 (PDF 2.0, revision 6). Passwords are never logged, echoed, or
        written anywhere — they go only into the encryption step.
      </span>
    </>
  ) : null;

  const unlockOptions = op === "unlock" ? (
    <>
      <label className="field">
        <span className="field-label">Document password</span>
        <span>
          <input
            className="input"
            type="password"
            value={unlockPassword}
            onChange={(e) => setUnlockPassword(e.target.value)}
            autoComplete="off"
            disabled={isRunning}
          />
        </span>
      </label>
      <span className="field-hint">
        Produces a decrypted copy; the locked original is only read, never modified.
        Decryption requires the correct password — OmniTools does not attempt to guess
        or crack it, and wrong attempts just fail with a clear message.
      </span>
    </>
  ) : null;

  const pageNumbersOptions = op === "page_numbers" ? (
    <>
      <label className="field">
        <span className="field-label">Number format</span>
        <span>
          <input
            className="input"
            type="text"
            value={pageNumbersFormat}
            onChange={(e) => setPageNumbersFormat(e.target.value)}
            placeholder="e.g. {n} or Page {n} of {total}"
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Start numbering at</span>
        <span>
          <input
            className="input"
            type="number"
            min={1}
            value={pageNumbersStart}
            onChange={(e) => setPageNumbersStart(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Font size (pt, 6–200)</span>
        <span>
          <input
            className="input"
            type="number"
            min={6}
            max={200}
            value={pageNumbersFontSize}
            onChange={(e) => setPageNumbersFontSize(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <Select
        label="Position"
        value={pageNumbersPosition}
        options={ANCHOR_OPTIONS}
        onChange={(value) => setPageNumbersPosition(value)}
      />
      <label className="field">
        <span className="field-label">Margin from page edge (pt, 0–300)</span>
        <span>
          <input
            className="input"
            type="number"
            min={0}
            max={300}
            value={pageNumbersMargin}
            onChange={(e) => setPageNumbersMargin(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <span className="field-hint">
        Tokens: {'{n}'} = page number, {'{total}'} = page count. Positions are visual, so a
        rotated page still gets numbers where you see them. Drawn with the PDF standard font
        (Helvetica, WinAnsi characters only).
      </span>
    </>
  ) : null;

  const watermarkOptions = op === "watermark" ? (
    <>
      <Select
        label="Stamp with"
        value={watermarkKind}
        options={[
          { value: "text", label: "Text" },
          { value: "image", label: "Image (PNG · JPEG)" },
        ]}
        onChange={(value) => setWatermarkKind(value)}
      />
      {watermarkKind === "text" ? (
        <>
          <label className="field">
            <span className="field-label">Watermark text</span>
            <span>
              <input
                className="input"
                type="text"
                value={watermarkText}
                onChange={(e) => setWatermarkText(e.target.value)}
                placeholder="e.g. DRAFT or CONFIDENTIAL"
                disabled={isRunning}
              />
            </span>
          </label>
          <Select
            label="Text colour"
            value={watermarkColor}
            options={[
              { value: "black", label: "Black" },
              { value: "dark_gray", label: "Dark gray" },
              { value: "red", label: "Red" },
            ]}
            onChange={(value) => setWatermarkColor(value)}
          />
          <label className="field">
            <span className="field-label">Font size (pt, 6–200)</span>
            <span>
              <input
                className="input"
                type="number"
                min={6}
                max={200}
                value={watermarkFontSize}
                onChange={(e) => setWatermarkFontSize(e.target.value)}
                disabled={isRunning}
              />
            </span>
          </label>
        </>
      ) : (
        <div className="option-group">
          <div className="option-row">
            <span className="option-label">Stamp image</span>
            <Button size="sm" onClick={() => void handleChooseStampImage()} disabled={isRunning}>
              {watermarkImagePath === "" ? "Choose image…" : "Change image…"}
            </Button>
          </div>
          <span className="option-hint">
            {watermarkImagePath === ""
              ? "No image chosen yet."
              : watermarkImagePath}
          </span>
          <label className="field">
            <span className="field-label">Width as % of page width (5–300)</span>
            <span>
              <input
                className="input"
                type="number"
                min={5}
                max={300}
                value={watermarkScale}
                onChange={(e) => setWatermarkScale(e.target.value)}
                disabled={isRunning}
              />
            </span>
            <span className="field-hint">
              Height follows the image's own aspect ratio.
            </span>
          </label>
        </div>
      )}
      <Select
        label="Position"
        value={watermarkPosition}
        options={ANCHOR_OPTIONS}
        onChange={(value) => setWatermarkPosition(value)}
      />
      <label className="field">
        <span className="field-label">Opacity (0–100%)</span>
        <span>
          <input
            className="input"
            type="number"
            min={0}
            max={100}
            value={watermarkOpacity}
            onChange={(e) => setWatermarkOpacity(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Rotation (degrees CCW, −180–180)</span>
        <span>
          <input
            className="input"
            type="number"
            min={-180}
            max={180}
            value={watermarkRotation}
            onChange={(e) => setWatermarkRotation(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <label className="field">
        <span className="field-label">Margin from page edge (pt, 0–300)</span>
        <span>
          <input
            className="input"
            type="number"
            min={0}
            max={300}
            value={watermarkMargin}
            onChange={(e) => setWatermarkMargin(e.target.value)}
            disabled={isRunning}
          />
        </span>
      </label>
      <span className="field-hint">
        The stamp is drawn underneath the page content (prepend). Watermark text uses the
        PDF standard font (WinAnsi characters only — accented Latin symbols work, other
        scripts do not). Image transparency (alpha) is not embedded — flattened pixels
        only. Positions are visual, so rotated pages still stamp where you see them.
      </span>
    </>
  ) : null;

  const compressOptions = op === "compress" ? (
    <span className="field-hint">
      Structural optimization only: prunes unused objects, renumbers, recompresses streams
      and writes object/xref streams. No image downsampling — that needs a raster engine
      OmniTools deliberately leaves out. The real before/after sizes are reported,
      including honest "no savings" results.
    </span>
  ) : null;

  const repairOptions = op === "repair" ? (
    <span className="field-hint">
      Experimental. Copies the file first — the original is never written in place.
      Lenient parsing and cross-reference reconstruction happen on the copy; the label
      tells you exactly what was done, including "clean load, verified copy" when a
      healthy file needs no repair at all.
    </span>
  ) : null;

  const options = (
    <div className="tool-options">
      <Select
        label="Operation"
        value={op}
        options={OP_SELECT_OPTIONS}
        onChange={(value) => setOp(value)}
        hint="Everything runs locally — files never leave this machine."
      />
      {metadataInspector}
      {metadataEditFields}
      {convertOptions}
      {protectOptions}
      {unlockOptions}
      {pageNumbersOptions}
      {watermarkOptions}
      {compressOptions}
      {repairOptions}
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
          onClick={() => void store.cancel()}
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
      dropLabel="Add PDFs"
      formatHint="PDF"
      multiple
      onFiles={handleFiles}
      onBrowse={pickPdfFiles}
      queue={queued}
      onSave={saveBatchOutput}
      onRemove={handleRemovePath}
      options={options}
      actionLabel={actionLabel}
      onAction={() => void handleRun()}
      actionDisabled={!canRunBatch}
      secondaryActions={secondaryActions}
    />
  );
}
