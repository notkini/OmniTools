import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AudioBatchTool,
  AudioFormatFields,
  AUDIO_EXTENSIONS,
  createAudioStore,
  isLossyFormat,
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
export function __resetAudioConvertStoreForTests(): void {
  store = null;
}

export default function AudioConvertPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [format, setFormat] = useState<AudioOutputFormat>("mp3");
  const [bitrateKbps, setBitrateKbps] = useState("192");

  const buildArgs = useCallback(
    () => ({
      request: {
        op: "convert",
        format,
        ...(isLossyFormat(format) ? { bitrateKbps: Number(bitrateKbps) } : {}),
      },
    }),
    [bitrateKbps, format],
  );

  return (
    <AudioBatchTool
      store={queueStore}
      dropLabel="Add audio files"
      formatHint="MP3 · WAV · OGG · FLAC · M4A · AAC · WMA · AIFF · ALAC"
      acceptExtensions={AUDIO_EXTENSIONS}
      acceptMessage="That file type is not audio"
      doneVerb="Converted"
      actionName="Convert"
      actionProgressLabel="Converting…"
      buildArgs={buildArgs}
      options={
        <>
          <AudioFormatFields
            idPrefix="audio-convert"
            format={format}
            onFormatChange={setFormat}
            bitrateKbps={bitrateKbps}
            onBitrateChange={setBitrateKbps}
          />
          <div className="option-group">
            <span className="option-label">Conversion notes</span>
            <span className="option-hint">
              The first audio stream is kept; video, subtitle and data streams
              are dropped. Original files are never modified.
            </span>
            <span className="option-hint">
              Output formats depend on the FFmpeg build installed on this
              machine. If an encoder is missing, FFmpeg&apos;s own error appears
              on that file — nothing is silently substituted.
            </span>
          </div>
        </>
      }
    />
  );
}
