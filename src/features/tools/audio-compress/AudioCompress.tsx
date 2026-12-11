import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AudioBatchTool,
  AUDIO_EXTENSIONS,
  BITRATE_OPTIONS_KBPS,
  createAudioStore,
} from "../audio-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createAudioStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetAudioCompressStoreForTests(): void {
  store = null;
}

const SAMPLE_RATE_OPTIONS: ReadonlyArray<{ value: string; label: string }> = [
  { value: "", label: "Keep original" },
  { value: "48000", label: "48 000 Hz" },
  { value: "44100", label: "44 100 Hz (CD)" },
  { value: "32000", label: "32 000 Hz" },
  { value: "22050", label: "22 050 Hz" },
  { value: "16000", label: "16 000 Hz" },
];

export default function AudioCompressPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [bitrateKbps, setBitrateKbps] = useState("128");
  const [sampleRateHz, setSampleRateHz] = useState("");

  const buildArgs = useCallback(
    () => ({
      request: {
        op: "compress",
        bitrateKbps: Number(bitrateKbps),
        ...(sampleRateHz !== "" ? { sampleRateHz: Number(sampleRateHz) } : {}),
      },
    }),
    [bitrateKbps, sampleRateHz],
  );

  return (
    <AudioBatchTool
      store={queueStore}
      dropLabel="Add audio to compress"
      formatHint="MP3 · OGG · M4A · WAV · FLAC · AAC · WMA · AIFF"
      acceptExtensions={AUDIO_EXTENSIONS}
      acceptMessage="That file type is not audio"
      doneVerb="Compressed"
      actionName="Compress"
      actionProgressLabel="Compressing…"
      buildArgs={buildArgs}
      options={
        <>
          <div className="option-group">
            <label className="option-label" htmlFor="audio-compress-bitrate">
              Target bitrate
            </label>
            <select
              id="audio-compress-bitrate"
              className="select"
              value={bitrateKbps}
              onChange={(event) => setBitrateKbps(event.target.value)}
            >
              {BITRATE_OPTIONS_KBPS.map((kbps) => (
                <option key={kbps} value={String(kbps)}>
                  {kbps} kbps
                </option>
              ))}
            </select>
            <span className="option-hint">
              Lower bitrates produce smaller files with less detail.
            </span>
          </div>
          <div className="option-group">
            <label className="option-label" htmlFor="audio-compress-sample-rate">
              Sample rate
            </label>
            <select
              id="audio-compress-sample-rate"
              className="select"
              value={sampleRateHz}
              onChange={(event) => setSampleRateHz(event.target.value)}
            >
              {SAMPLE_RATE_OPTIONS.map((option) => (
                <option key={option.value} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
          </div>
          <div className="option-group">
            <span className="option-label">Output container</span>
            <span className="option-hint">
              MP3 stays MP3, OGG/Opus stays OGG, and M4A/AAC stays M4A. WAV,
              FLAC, WMA and other sources become MP3 — the only honest way to
              shrink them.
            </span>
            <span className="option-hint">
              Compression re-encodes lossy audio once; repeated runs compound
              quality loss.
            </span>
          </div>
        </>
      }
    />
  );
}
