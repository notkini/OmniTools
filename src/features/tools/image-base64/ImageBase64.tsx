import { useCallback, useEffect, useMemo, useState } from "react";
import { Select } from "../../../components/ui/Select";
import { pickBase64Files, tauriInvokeAdapter } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import { ImageBatchTool, createImageExStore } from "../image-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createImageExStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetImageBase64StoreForTests(): void {
  store = null;
}

const ENCODE_EXTENSIONS = new Set([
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

const DECODE_EXTENSIONS = new Set<string>(); // any text file; Rust validates the payload

export default function ImageBase64Page() {
  const queueStore = useMemo(() => getStore(), []);
  const [mode, setMode] = useState<"encode" | "decode">("encode");
  const [, setSnapshot] = useState(() => queueStore.getState());

  useEffect(() => queueStore.subscribe(() => setSnapshot(queueStore.getState())), [queueStore]);

  const handleModeChange = useCallback(
    (next: "encode" | "decode") => {
      if (next === mode || queueStore.getState().phase === "running") return;
      const ids = queueStore
        .getState()
        .rows.map((row) => row.stagedFileId)
        .filter((id): id is string => id !== undefined);
      if (ids.length > 0) {
        void tauriInvokeAdapter("discard_staged", { stagedFileIds: ids }).catch(() => {
          // Best-effort housekeeping; TempDir also purges on exit.
        });
      }
      queueStore.reset();
      setMode(next);
      setSnapshot(queueStore.getState());
    },
    [mode, queueStore],
  );

  const buildArgs = useCallback(
    () => ({ request: { op: mode === "encode" ? "base64_encode" : "base64_decode" } }),
    [mode],
  );

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel={mode === "encode" ? "Add images" : "Add Base64 files"}
      formatHint={
        mode === "encode" ? "Any image · Base64 data URI output" : "TXT · BASE64 · plain data URI"
      }
      acceptExtensions={mode === "encode" ? ENCODE_EXTENSIONS : DECODE_EXTENSIONS}
      acceptMessage="That file type cannot be encoded as Base64"
      doneVerb={mode === "encode" ? "Encoded" : "Decoded"}
      actionName={mode === "encode" ? "Encode" : "Decode"}
      actionProgressLabel={mode === "encode" ? "Encoding…" : "Decoding…"}
      buildArgs={buildArgs}
      onBrowse={mode === "encode" ? undefined : pickBase64Files}
      options={
        <div className="tool-options">
          <Select
            label="Direction"
            value={mode}
            options={[
              { value: "encode", label: "Image → Base64 data URI" },
              { value: "decode", label: "Base64 → image" },
            ]}
            onChange={(value) => handleModeChange(value as "encode" | "decode")}
            hint="Switching direction clears the current queue."
          />
          <span className="option-hint">
            {mode === "encode"
              ? "Writes a text file containing a data: URI that can be pasted into HTML or CSS."
              : "Reads a text file containing a data URI or plain Base64 and restores the image it holds."}
          </span>
        </div>
      }
    />
  );
}
