import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  VideoBatchTool,
  VideoEncodingFields,
  VIDEO_EXTENSIONS,
  createVideoStore,
  type VideoOutputFormat,
  type VideoQuality,
  type VideoResolution,
} from "../video-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createVideoStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetVideoConvertStoreForTests(): void {
  store = null;
}

export default function VideoConvertPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [format, setFormat] = useState<VideoOutputFormat>("mp4");
  const [quality, setQuality] = useState<VideoQuality>("balanced");
  const [resolution, setResolution] = useState<VideoResolution>("original");
  const [audioBitrateKbps, setAudioBitrateKbps] = useState("128");

  const buildArgs = useCallback(
    () => ({
      request: {
        op: "convert",
        format,
        quality,
        resolution,
        audioBitrateKbps: Number(audioBitrateKbps),
      },
    }),
    [audioBitrateKbps, format, quality, resolution],
  );

  return (
    <VideoBatchTool
      store={queueStore}
      dropLabel="Add videos to convert"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Converted"
      actionName="Convert"
      actionProgressLabel="Converting…"
      buildArgs={buildArgs}
      options={
        <>
          <VideoEncodingFields
            idPrefix="video-convert"
            format={format}
            onFormatChange={setFormat}
            quality={quality}
            onQualityChange={setQuality}
            resolution={resolution}
            onResolutionChange={setResolution}
            audioBitrateKbps={audioBitrateKbps}
            onAudioBitrateChange={setAudioBitrateKbps}
          />
          <div className="option-group">
            <span className="option-label">Conversion notes</span>
            <span className="option-hint">
              Video is re-encoded and the first audio track is kept; subtitle
              and data streams are dropped. Original files are never modified.
            </span>
            <span className="option-hint">
              Output depends on the FFmpeg build installed on this machine. If
              an encoder is missing, FFmpeg&apos;s own error appears on that
              file — nothing is silently substituted.
            </span>
          </div>
        </>
      }
    />
  );
}
