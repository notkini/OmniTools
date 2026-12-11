import { useCallback, useMemo, useState } from "react";
import { pickVideoFiles } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AudioBatchTool,
  AudioFormatFields,
  createAudioStore,
  isLossyFormat,
  VIDEO_EXTENSIONS,
  type AudioOutputFormat,
} from "../audio-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createAudioStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetAudioExtractStoreForTests(): void {
  store = null;
}

export default function AudioExtractPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [format, setFormat] = useState<AudioOutputFormat>("mp3");
  const [bitrateKbps, setBitrateKbps] = useState("192");

  const buildArgs = useCallback(
    () => ({
      request: {
        op: "extract",
        format,
        ...(isLossyFormat(format) ? { bitrateKbps: Number(bitrateKbps) } : {}),
      },
    }),
    [bitrateKbps, format],
  );

  return (
    <AudioBatchTool
      store={queueStore}
      dropLabel="Add videos"
      formatHint="MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP"
      acceptExtensions={VIDEO_EXTENSIONS}
      acceptMessage="That file type is not a video"
      doneVerb="Extracted"
      actionName="Extract audio"
      actionProgressLabel="Extracting…"
      onBrowse={pickVideoFiles}
      buildArgs={buildArgs}
      options={
        <>
          <AudioFormatFields
            idPrefix="audio-extract"
            format={format}
            onFormatChange={setFormat}
            bitrateKbps={bitrateKbps}
            onBitrateChange={setBitrateKbps}
          />
          <div className="option-group">
            <span className="option-label">Extraction notes</span>
            <span className="option-hint">
              The first audio track (0:a:0) is extracted; video, subtitles and
              data streams are discarded. Videos without an audio track are
              reported per file — nothing silent is produced.
            </span>
            <span className="option-hint">
              Audio-only files are not accepted here: use the Audio Converter
              for those.
            </span>
          </div>
        </>
      }
    />
  );
}
