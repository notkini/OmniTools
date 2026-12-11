import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  VideoBatchTool,
  VideoEncodingFields,
  VIDEO_EXTENSIONS,
  createVideoStore,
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
export function __resetVideoCompressStoreForTests(): void {
  store = null;
}

export default function VideoCompressPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [quality, setQuality] = useState<VideoQuality>("balanced");
  const [resolution, setResolution] = useState<VideoResolution>("p720");
  const [audioBitrateKbps, setAudioBitrateKbps] = useState("128");

  const buildArgs = useCallback(
    () => ({
      request: {
        op: "compress",
        quality,
        resolution,
        audioBitrateKbps: Number(audioBitrateKbps),
      },
    }),
    [audioBitrateKbps, quality, resolution],
  );

  return (
    <VideoBatchTool
      store={queueStore}
      dropLabel="Add videos to compress"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Compressed"
      actionName="Compress"
      actionProgressLabel="Compressing…"
      buildArgs={buildArgs}
      options={
        <>
          <VideoEncodingFields
            idPrefix="video-compress"
            quality={quality}
            onQualityChange={setQuality}
            resolution={resolution}
            onResolutionChange={setResolution}
            audioBitrateKbps={audioBitrateKbps}
            onAudioBitrateChange={setAudioBitrateKbps}
          />
          <div className="option-group">
            <span className="option-label">Compression notes</span>
            <span className="option-hint">
              Compressed copies are always MP4 (H.264 + AAC) with a
              <code> -compressed </code>
              suffix. Lower the resolution cap and quality for smaller files;
              a cap never upscales a smaller source.
            </span>
            <span className="option-hint">
              Re-encoding always loses a little detail once. The original file
              is never modified.
            </span>
          </div>
        </>
      }
    />
  );
}
