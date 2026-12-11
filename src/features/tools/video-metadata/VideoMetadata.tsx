import { useCallback, useMemo, useState } from "react";
import { RefreshCw } from "lucide-react";
import type { FileQueueItem } from "../../../components/ui/FileQueue";
import { ToolWorkspace } from "../../../components/ui/ToolWorkspace";
import { useToast } from "../../../components/feedback/Toast";
import { parseToolError } from "../../../shared/fs/errors";
import { pickVideoFiles, tauriInvokeAdapter } from "../../../shared/fs/invoke";
import {
  VideoEngineStatus,
  VIDEO_EXTENSIONS,
  VIDEO_METADATA_COMMAND,
  basenameOf,
  extensionOf,
  formatBytes,
  formatDuration,
  useVideoEngineInfo,
} from "../video-shared";

interface VideoStreamReport {
  index: number;
  kind: string;
  codec: string | null;
  width: number | null;
  height: number | null;
  frameRate: number | null;
  sampleRateHz: number | null;
  channels: number | null;
  bitrateKbps: number | null;
  language: string | null;
}

interface VideoMetadataReport {
  path: string;
  fileName: string;
  fileSizeBytes: number;
  container: string;
  durationSeconds: number | null;
  bitrateKbps: number | null;
  width: number | null;
  height: number | null;
  videoCodec: string | null;
  frameRate: number | null;
  audioCodec: string | null;
  sampleRateHz: number | null;
  channels: number | null;
  streamCount: number;
  streams: VideoStreamReport[];
  entries: { key: string; value: string }[];
  error: { code: string; message: string } | null;
}

function formatFrameRate(rate: number | null): string | null {
  if (rate === null || !Number.isFinite(rate) || rate <= 0) return null;
  return `${rate.toFixed(2).replace(/\.?0+$/, "")} fps`;
}

function channelLabel(channels: number): string {
  if (channels === 1) return "Mono";
  if (channels === 2) return "Stereo";
  return `${channels} channels`;
}

/**
 * Read-only video metadata inspector. It never writes, converts, or stages
 * anything — every value comes from a real ffprobe read, and a missing engine
 * or unreadable file is an honest per-file error.
 */
export default function VideoMetadataPage() {
  const toast = useToast();
  const { info: engineInfo, recheck } = useVideoEngineInfo();
  const [paths, setPaths] = useState<string[]>([]);
  const [reports, setReports] = useState<Map<string, VideoMetadataReport>>(
    new Map(),
  );
  const [failures, setFailures] = useState<Map<string, string>>(new Map());
  const [pending, setPending] = useState<Set<string>>(new Set());

  const inspect = useCallback(
    async (batch: string[]) => {
      if (batch.length === 0) return;
      setPending((current) => {
        const next = new Set(current);
        for (const path of batch) next.add(path);
        return next;
      });
      try {
        const result = await tauriInvokeAdapter(VIDEO_METADATA_COMMAND, {
          paths: batch,
        });
        if (!Array.isArray(result)) return;
        setReports((current) => {
          const next = new Map(current);
          for (const report of result as VideoMetadataReport[]) {
            if (typeof report?.path === "string") next.set(report.path, report);
          }
          return next;
        });
        setFailures((current) => {
          const next = new Map(current);
          for (const path of batch) next.delete(path);
          return next;
        });
      } catch (error) {
        const toolError = parseToolError(error);
        const message =
          toolError.message || "Metadata inspection failed for this file.";
        setFailures((current) => {
          const next = new Map(current);
          for (const path of batch) next.set(path, message);
          return next;
        });
        toast(`Metadata inspection failed: ${message}`, "error");
      } finally {
        setPending((current) => {
          const next = new Set(current);
          for (const path of batch) next.delete(path);
          return next;
        });
      }
    },
    [toast],
  );

  const handleFiles = useCallback(
    (incoming: string[]) => {
      const accepted: string[] = [];
      const rejected: string[] = [];
      for (const path of incoming) {
        if (VIDEO_EXTENSIONS.has(extensionOf(path))) accepted.push(path);
        else rejected.push(path);
      }
      if (rejected.length > 0) {
        const names = rejected.map(basenameOf);
        const shown = names.slice(0, 3).join(", ");
        const more = names.length > 3 ? ` and ${names.length - 3} more` : "";
        toast(`That file type is not a video: ${shown}${more}`, "error");
      }
      const fresh = accepted.filter((path) => !paths.includes(path));
      if (fresh.length === 0) return;
      setPaths((current) => [...current, ...fresh]);
      void inspect(fresh);
    },
    [inspect, paths, toast],
  );

  const handleRemove = useCallback((path: string) => {
    setPaths((current) => current.filter((item) => item !== path));
    setReports((current) => {
      const next = new Map(current);
      next.delete(path);
      return next;
    });
    setFailures((current) => {
      const next = new Map(current);
      next.delete(path);
      return next;
    });
  }, []);

  const handleClear = useCallback(() => {
    setPaths([]);
    setReports(new Map());
    setFailures(new Map());
    setPending(new Set());
  }, []);

  const queue = useMemo<FileQueueItem[]>(
    () =>
      paths.map((path) => {
        const report = reports.get(path);
        const failure = failures.get(path);
        const isPending = pending.has(path) || (report === undefined && failure === undefined);
        const status: FileQueueItem["status"] = isPending
          ? "running"
          : report?.error !== null && report?.error !== undefined
            ? "error"
            : failure !== undefined
              ? "error"
              : "done";
        const dimensions =
          report?.width !== null &&
          report?.width !== undefined &&
          report?.height !== null &&
          report?.height !== undefined
            ? `${report.width} × ${report.height}`
            : undefined;
        return {
          id: path,
          path,
          name: basenameOf(path),
          status,
          size:
            report !== undefined && report.fileSizeBytes > 0
              ? formatBytes(report.fileSizeBytes)
              : undefined,
          format: report?.container ?? extensionOf(path).toUpperCase(),
          dimensions,
          duration:
            typeof report?.durationSeconds === "number"
              ? formatDuration(report.durationSeconds)
              : undefined,
          message: report?.error?.message ?? failure,
        };
      }),
    [failures, paths, pending, reports],
  );

  const orderedReports = paths
    .map((path) => reports.get(path))
    .filter((report): report is VideoMetadataReport => report !== undefined);

  const preview =
    orderedReports.length > 0 ? (
      <div className="metadata-list" aria-label="Video metadata reports">
        {orderedReports.map((report) => {
          const summaryParts = [
            report.container,
            report.durationSeconds !== null
              ? formatDuration(report.durationSeconds)
              : null,
            report.width !== null && report.height !== null
              ? `${report.width} × ${report.height}`
              : null,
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
              ) : (
                <dl className="metadata-entries">
                  <div>
                    <dt>Container</dt>
                    <dd>{report.container}</dd>
                  </div>
                  {report.durationSeconds !== null ? (
                    <div>
                      <dt>Duration</dt>
                      <dd>{formatDuration(report.durationSeconds)}</dd>
                    </div>
                  ) : null}
                  {report.bitrateKbps !== null ? (
                    <div>
                      <dt>Overall bitrate</dt>
                      <dd>{report.bitrateKbps} kbps</dd>
                    </div>
                  ) : null}
                  {report.width !== null && report.height !== null ? (
                    <div>
                      <dt>Resolution</dt>
                      <dd>
                        {report.width} × {report.height}
                      </dd>
                    </div>
                  ) : null}
                  {report.videoCodec !== null ? (
                    <div>
                      <dt>Video codec</dt>
                      <dd>{report.videoCodec}</dd>
                    </div>
                  ) : null}
                  {formatFrameRate(report.frameRate) !== null ? (
                    <div>
                      <dt>Frame rate</dt>
                      <dd>{formatFrameRate(report.frameRate)}</dd>
                    </div>
                  ) : null}
                  {report.audioCodec !== null ? (
                    <div>
                      <dt>Audio codec</dt>
                      <dd>{report.audioCodec}</dd>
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
                  <div>
                    <dt>Streams</dt>
                    <dd>{report.streamCount}</dd>
                  </div>
                  {report.streams.map((stream) => {
                    const parts = [
                      stream.codec,
                      stream.width !== null && stream.height !== null
                        ? `${stream.width} × ${stream.height}`
                        : null,
                      formatFrameRate(stream.frameRate),
                      stream.sampleRateHz !== null
                        ? `${(stream.sampleRateHz / 1000).toFixed(1)} kHz`
                        : null,
                      stream.channels !== null
                        ? channelLabel(stream.channels)
                        : null,
                      stream.bitrateKbps !== null
                        ? `${stream.bitrateKbps} kbps`
                        : null,
                      stream.language,
                    ].filter((part): part is string => part !== null);
                    return (
                      <div key={`stream-${stream.index}`}>
                        <dt>
                          #{stream.index} {stream.kind}
                        </dt>
                        <dd>{parts.join(" · ") || "No details reported"}</dd>
                      </div>
                    );
                  })}
                  {report.entries.map((entry) => (
                    <div key={`${entry.key}-${entry.value}`}>
                      <dt>{entry.key}</dt>
                      <dd>{entry.value}</dd>
                    </div>
                  ))}
                </dl>
              )}
              {report.error === null && report.entries.length === 0 ? (
                <p className="option-hint">No embedded tags found in this file.</p>
              ) : null}
            </details>
          );
        })}
      </div>
    ) : undefined;

  return (
    <ToolWorkspace
      dropLabel="Add videos to inspect"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      multiple
      onFiles={handleFiles}
      onBrowse={pickVideoFiles}
      queue={queue}
      onRemove={handleRemove}
      options={
        <div className="tool-options">
          <VideoEngineStatus info={engineInfo} onRecheck={recheck} />
          <div className="option-group">
            <span className="option-label">Read-only inspection</span>
            <span className="option-hint">
              Container, codecs, resolution, duration, streams and embedded tags
              are read locally with ffprobe. Nothing is modified, converted, or
              saved.
            </span>
          </div>
        </div>
      }
      preview={preview}
      previewAriaLabel="Video metadata reports"
      secondaryActions={
        paths.length > 0 ? (
          <button
            type="button"
            className="action-button action-button--secondary"
            onClick={handleClear}
          >
            <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />
            Clear results
          </button>
        ) : undefined
      }
    />
  );
}
