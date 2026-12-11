import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useToast } from "../../../components/feedback/Toast";
import { parseToolError } from "../../../shared/fs/errors";
import { tauriInvokeAdapter } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import {
  ImageBatchTool,
  basenameOf,
  createImageExStore,
} from "../image-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createImageExStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetImageMetadataStoreForTests(): void {
  store = null;
}

const ACCEPTED_EXTENSIONS = new Set([
  "png",
  "jpg",
  "jpeg",
  "webp",
  "gif",
  "bmp",
  "tif",
  "tiff",
  "ico",
  "avif",
  "svg",
  "heic",
  "heif",
]);

interface MetadataEntry {
  group: string;
  key: string;
  value: string;
}

interface MetadataReport {
  path: string;
  format: string;
  width: number | null;
  height: number | null;
  fileSizeBytes: number;
  entries: MetadataEntry[];
  strippable: boolean;
  note: string | null;
  error: { code: string; message: string } | null;
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}

export default function ImageMetadataPage() {
  const toast = useToast();
  const queueStore = useMemo(() => getStore(), []);
  const [snapshot, setSnapshot] = useState(() => queueStore.getState());
  const [reports, setReports] = useState<Map<string, MetadataReport>>(new Map());
  const [stripEnabled, setStripEnabled] = useState(true);
  const requested = useRef(new Set<string>());

  useEffect(() => queueStore.subscribe(() => setSnapshot(queueStore.getState())), [queueStore]);

  // Inspect every newly queued path once. Failures are per-file reports.
  useEffect(() => {
    const missing = snapshot.rows
      .map((row) => row.path)
      .filter((path) => !requested.current.has(path));
    if (missing.length === 0) return;
    for (const path of missing) requested.current.add(path);
    void tauriInvokeAdapter("image_metadata", { paths: missing })
      .then((result) => {
        if (!Array.isArray(result)) return;
        setReports((current) => {
          const next = new Map(current);
          for (const report of result as MetadataReport[]) {
            if (typeof report?.path === "string") next.set(report.path, report);
          }
          return next;
        });
      })
      .catch((error) => {
        for (const path of missing) requested.current.delete(path);
        const toolError = parseToolError(error);
        toast(`Metadata inspection failed: ${toolError.message || "unknown error"}`, "error");
      });
  }, [snapshot.rows, toast]);

  const orderedReports = snapshot.rows
    .map((row) => reports.get(row.path))
    .filter((report): report is MetadataReport => report !== undefined);

  const anyStrippable = orderedReports.some((report) => report.strippable);
  const buildArgs = useCallback(
    () => ({ request: { op: "metadata_strip" } }),
    [],
  );

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel="Add images to inspect"
      formatHint="PNG · JPEG · WebP show full EXIF/XMP · other formats show file facts"
      acceptExtensions={ACCEPTED_EXTENSIONS}
      acceptMessage="That file type cannot be inspected"
      doneVerb="Stripped"
      actionName="Strip metadata"
      actionProgressLabel="Stripping…"
      buildArgs={buildArgs}
      actionDisabled={!stripEnabled || !anyStrippable}
      preview={
        orderedReports.length > 0 ? (
          <div className="metadata-list" aria-label="Metadata reports">
            {orderedReports.map((report) => (
              <details
                key={report.path}
                className="metadata-group"
                open={orderedReports.length === 1}
              >
                <summary className="metadata-summary">
                  <span className="metadata-file">{basenameOf(report.path)}</span>
                  <span className="metadata-meta">
                    {report.format.toUpperCase()}
                    {report.width !== null && report.height !== null
                      ? ` · ${report.width} × ${report.height}`
                      : ""}
                    {` · ${formatBytes(report.fileSizeBytes)}`}
                  </span>
                </summary>
                {report.error !== null ? (
                  <p className="file-error" role="alert">
                    {report.error.message}
                  </p>
                ) : null}
                {report.note !== null ? (
                  <p className="option-hint">{report.note}</p>
                ) : null}
                {report.entries.length > 0 ? (
                  <dl className="metadata-entries">
                    {report.entries.map((entry, index) => (
                      <div key={`${entry.group}-${entry.key}-${index}`}>
                        <dt>
                          {entry.group} · {entry.key}
                        </dt>
                        <dd>{entry.value}</dd>
                      </div>
                    ))}
                  </dl>
                ) : report.error === null ? (
                  <p className="option-hint">No metadata entries found.</p>
                ) : null}
                {!report.strippable && report.error === null ? (
                  <p className="option-hint">
                    Export removal supports JPEG, PNG and WebP. This format can
                    be inspected but not stripped.
                  </p>
                ) : null}
              </details>
            ))}
          </div>
        ) : undefined
      }
      options={
        <div className="tool-options">
          <div className="option-group">
            <label className="option-label option-label--toggle" htmlFor="metadata-strip-toggle">
              Remove metadata from exported copies
              <input
                id="metadata-strip-toggle"
                type="checkbox"
                checked={stripEnabled}
                onChange={(event) => setStripEnabled(event.target.checked)}
              />
            </label>
            <span className="option-hint">
              Off means inspection only. On exports a copy with EXIF, GPS, XMP,
              IPTC and PNG text removed; pixels and the ICC colour profile are
              left untouched. Original files are never modified.
            </span>
            {stripEnabled && !anyStrippable && orderedReports.length > 0 ? (
              <span className="option-hint">
                None of the queued files can be stripped — JPEG, PNG or WebP is
                required.
              </span>
            ) : null}
          </div>
        </div>
      }
    />
  );
}
