import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Button } from "../../../components/ui/Button";
import { useToast } from "../../../components/feedback/Toast";
import { parseToolError } from "../../../shared/fs/errors";
import { tauriInvokeAdapter } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AudioBatchTool,
  AUDIO_EXTENSIONS,
  AUDIO_METADATA_COMMAND,
  basenameOf,
  createAudioStore,
  formatBytes,
  formatDuration,
} from "../audio-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createAudioStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetAudioMetadataStoreForTests(): void {
  store = null;
}

interface AudioTagSet {
  title?: string | null;
  artist?: string | null;
  album?: string | null;
  albumArtist?: string | null;
  year?: string | null;
  track?: string | null;
  genre?: string | null;
  comment?: string | null;
}

interface AudioMetadataReport {
  path: string;
  fileName: string;
  fileSizeBytes: number;
  format: string;
  durationSeconds: number | null;
  bitrateKbps: number | null;
  sampleRateHz: number | null;
  channels: number | null;
  codec: string | null;
  tags: AudioTagSet;
  entries: { key: string; value: string }[];
  writable: boolean;
  note: string | null;
  error: { code: string; message: string } | null;
}

const TAG_FIELDS: ReadonlyArray<{
  key: keyof AudioTagSet;
  label: string;
  placeholder: string;
}> = [
  { key: "title", label: "Title", placeholder: "Song title" },
  { key: "artist", label: "Artist", placeholder: "Performing artist" },
  { key: "album", label: "Album", placeholder: "Album name" },
  { key: "albumArtist", label: "Album artist", placeholder: "Album artist" },
  { key: "year", label: "Year", placeholder: "e.g. 2026" },
  { key: "track", label: "Track", placeholder: "e.g. 3" },
  { key: "genre", label: "Genre", placeholder: "e.g. Ambient" },
  { key: "comment", label: "Comment", placeholder: "Optional note" },
];

type TagKey = (typeof TAG_FIELDS)[number]["key"];
type TagValues = Record<TagKey, string>;

const EMPTY_TAGS: TagValues = {
  title: "",
  artist: "",
  album: "",
  albumArtist: "",
  year: "",
  track: "",
  genre: "",
  comment: "",
};

function valuesFromReport(tags: AudioTagSet | undefined): TagValues {
  return {
    title: tags?.title ?? "",
    artist: tags?.artist ?? "",
    album: tags?.album ?? "",
    albumArtist: tags?.albumArtist ?? "",
    year: tags?.year ?? "",
    track: tags?.track ?? "",
    genre: tags?.genre ?? "",
    comment: tags?.comment ?? "",
  };
}

function channelLabel(channels: number): string {
  if (channels === 1) return "Mono";
  if (channels === 2) return "Stereo";
  return `${channels} channels`;
}

export default function AudioMetadataPage() {
  const toast = useToast();
  const queueStore = useMemo(() => getStore(), []);
  const [snapshot, setSnapshot] = useState(() => queueStore.getState());
  const [reports, setReports] = useState<Map<string, AudioMetadataReport>>(new Map());
  const [tags, setTags] = useState<TagValues>(EMPTY_TAGS);
  const requested = useRef(new Set<string>());
  const prefilled = useRef(false);

  useEffect(() => queueStore.subscribe(() => setSnapshot(queueStore.getState())), [queueStore]);

  // Inspect every newly queued path once. Failures are per-file reports.
  useEffect(() => {
    const missing = snapshot.rows
      .map((row) => row.path)
      .filter((path) => !requested.current.has(path));
    if (missing.length === 0) return;
    for (const path of missing) requested.current.add(path);
    void tauriInvokeAdapter(AUDIO_METADATA_COMMAND, { paths: missing })
      .then((result) => {
        if (!Array.isArray(result)) return;
        setReports((current) => {
          const next = new Map(current);
          for (const report of result as AudioMetadataReport[]) {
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
    .filter((report): report is AudioMetadataReport => report !== undefined);

  const firstReadable = orderedReports.find((report) => report.error === null);

  // Prefill once from the first readable file so a single-file edit is
  // immediate. The values remain fully editable and apply to every row.
  useEffect(() => {
    if (prefilled.current || firstReadable === undefined) return;
    prefilled.current = true;
    setTags(valuesFromReport(firstReadable.tags));
  }, [firstReadable]);

  const setTag = useCallback((key: TagKey, value: string) => {
    setTags((current) => ({ ...current, [key]: value }));
  }, []);

  const reloadTags = useCallback(() => {
    if (firstReadable === undefined) {
      toast("No readable tags to prefill from yet.", "error");
      return;
    }
    setTags(valuesFromReport(firstReadable.tags));
  }, [firstReadable, toast]);

  const hasValues = TAG_FIELDS.some((field) => tags[field.key].trim() !== "");
  const anyWritable = orderedReports.some(
    (report) => report.error === null && report.writable,
  );
  const noWritable = orderedReports.length > 0 && !anyWritable;

  const buildArgs = useCallback(() => {
    if (!hasValues) {
      return "Enter at least one tag value to write.";
    }
    const payload: Record<string, string> = {};
    for (const field of TAG_FIELDS) {
      // Empty values are intentional: they clear that tag on every file.
      payload[field.key] = tags[field.key];
    }
    return { request: { op: "metadata", tags: payload } };
  }, [hasValues, tags]);

  const preview =
    orderedReports.length > 0 ? (
      <div className="metadata-list" aria-label="Audio metadata reports">
        {orderedReports.map((report) => {
          const summaryParts = [
            report.format,
            report.durationSeconds !== null
              ? formatDuration(report.durationSeconds)
              : null,
            report.bitrateKbps !== null ? `${report.bitrateKbps} kbps` : null,
            formatBytes(report.fileSizeBytes),
          ].filter((part): part is string => part !== null && part !== "");
          return (
            <details
              key={report.path}
              className="metadata-group"
              open={orderedReports.length === 1}
            >
              <summary className="metadata-summary">
                <span className="metadata-file">
                  {report.fileName || basenameOf(report.path)}
                </span>
                <span className="metadata-meta">{summaryParts.join(" · ")}</span>
              </summary>
              {report.error !== null ? (
                <p className="file-error" role="alert">
                  {report.error.message}
                </p>
              ) : null}
              {report.note !== null ? <p className="option-hint">{report.note}</p> : null}
              {report.error === null ? (
                <dl className="metadata-entries">
                  {report.codec !== null ? (
                    <div>
                      <dt>Codec</dt>
                      <dd>{report.codec}</dd>
                    </div>
                  ) : null}
                  {report.sampleRateHz !== null ? (
                    <div>
                      <dt>Sample rate</dt>
                      <dd>{(report.sampleRateHz / 1000).toFixed(1)} kHz</dd>
                    </div>
                  ) : null}
                  {report.channels !== null ? (
                    <div>
                      <dt>Channels</dt>
                      <dd>{channelLabel(report.channels)}</dd>
                    </div>
                  ) : null}
                  {report.durationSeconds !== null ? (
                    <div>
                      <dt>Duration</dt>
                      <dd>{formatDuration(report.durationSeconds)}</dd>
                    </div>
                  ) : null}
                  {report.entries.map((entry) => (
                    <div key={`${entry.key}-${entry.value}`}>
                      <dt>{entry.key}</dt>
                      <dd>{entry.value}</dd>
                    </div>
                  ))}
                </dl>
              ) : null}
              {report.error === null && report.entries.length === 0 ? (
                <p className="option-hint">No embedded tags found in this file.</p>
              ) : null}
              {report.error === null && !report.writable ? (
                <p className="option-hint">
                  This container cannot store tags reliably. Convert it to MP3,
                  OGG, FLAC, M4A or WAV first.
                </p>
              ) : null}
            </details>
          );
        })}
      </div>
    ) : undefined;

  return (
    <AudioBatchTool
      store={queueStore}
      dropLabel="Add audio to inspect"
      formatHint="MP3 · WAV · OGG · FLAC · M4A · AAC · WMA · AIFF"
      acceptExtensions={AUDIO_EXTENSIONS}
      acceptMessage="That file type is not audio"
      doneVerb="Tagged"
      actionName="Write tags"
      actionProgressLabel="Writing tags…"
      buildArgs={buildArgs}
      actionDisabled={!hasValues || noWritable}
      preview={preview}
      options={
        <>
          <div className="option-group">
            <div className="option-row">
              <span className="option-label">Tag values</span>
              <Button
                size="sm"
                onClick={reloadTags}
                disabled={firstReadable === undefined}
              >
                Reload from first file
              </Button>
            </div>
            <span className="option-hint">
              Values are written to every queued file. A blank field clears that
              tag on each file. The original files are never modified — tagged
              copies are staged for saving.
            </span>
            {snapshot.rows.length > 1 ? (
              <span className="option-hint">
                All {snapshot.rows.length} files receive these same values.
              </span>
            ) : null}
          </div>
          {TAG_FIELDS.map((field) => (
            <div className="option-row" key={field.key}>
              <label className="option-label" htmlFor={`audio-tag-${field.key}`}>
                {field.label}
              </label>
              <input
                id={`audio-tag-${field.key}`}
                className="input"
                type="text"
                value={tags[field.key]}
                placeholder={field.placeholder}
                onChange={(event) => setTag(field.key, event.target.value)}
              />
            </div>
          ))}
          {!hasValues ? (
            <span className="option-hint">
              Enter at least one value (or reload from a file) to enable the
              write.
            </span>
          ) : null}
          {noWritable ? (
            <span className="option-hint" role="alert">
              None of the queued files can store tags. Convert them to MP3, OGG,
              FLAC, M4A or WAV first.
            </span>
          ) : null}
        </>
      }
    />
  );
}
