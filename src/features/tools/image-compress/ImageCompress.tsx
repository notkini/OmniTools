import { useCallback, useMemo, useState } from "react";
import type { QueueStore } from "../../../shared/queue/store";
import {
  ImageBatchTool,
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
export function __resetImageCompressStoreForTests(): void {
  store = null;
}

const ACCEPTED_EXTENSIONS = new Set(["png", "jpg", "jpeg", "webp"]);

export default function ImageCompressPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [quality, setQuality] = useState(80);

  const buildArgs = useCallback(
    () => ({ request: { op: "compress", quality } }),
    [quality],
  );

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel="Add images"
      formatHint="PNG · JPEG · WebP"
      acceptExtensions={ACCEPTED_EXTENSIONS}
      acceptMessage="Only PNG, JPEG and WebP images can be compressed"
      doneVerb="Compressed"
      actionName="Compress"
      actionProgressLabel="Compressing…"
      buildArgs={buildArgs}
      options={
        <div className="tool-options">
          <div className="option-group">
            <div className="option-row">
              <label className="option-label" htmlFor="compress-quality">
                JPEG quality
              </label>
              <input
                id="compress-quality"
                type="range"
                min="1"
                max="100"
                value={quality}
                onChange={(event) => setQuality(Number(event.target.value))}
              />
              <span className="option-value">{quality}</span>
            </div>
            <span className="option-hint">
              JPEG is re-encoded at this quality. PNG and WebP are re-compressed
              losslessly and replaced only when the result is smaller than the
              original.
            </span>
          </div>
        </div>
      }
    />
  );
}
