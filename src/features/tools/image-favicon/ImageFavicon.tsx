import { useCallback, useMemo } from "react";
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
export function __resetImageFaviconStoreForTests(): void {
  store = null;
}

const ACCEPTED_EXTENSIONS = new Set([
  "png",
  "jpg",
  "jpeg",
  "webp",
  "bmp",
  "gif",
  "tif",
  "tiff",
  "ico",
  "svg",
]);

export default function ImageFaviconPage() {
  const queueStore = useMemo(() => getStore(), []);
  const buildArgs = useCallback(() => ({ request: { op: "favicon" } }), []);

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel="Add a source image"
      formatHint="PNG · JPEG · WebP · BMP · GIF · TIFF · ICO · SVG"
      acceptExtensions={ACCEPTED_EXTENSIONS}
      acceptMessage="That file type cannot be turned into a favicon"
      doneVerb="Generated"
      actionName="Generate favicon"
      actionProgressLabel="Generating favicons…"
      buildArgs={buildArgs}
      options={
        <div className="tool-options">
          <div className="option-group">
            <span className="option-label">Multi-size ICO</span>
            <span className="option-hint">
              Each source is center-cropped to a square and exported as one ICO
              containing 16, 32, 48 and 256 px entries (sizes larger than the
              source are skipped). Suitable for browser tabs and app icons.
            </span>
          </div>
        </div>
      }
    />
  );
}
