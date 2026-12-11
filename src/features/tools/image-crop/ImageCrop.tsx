import { useCallback, useEffect, useMemo, useState } from "react";
import { Select, TextInput } from "../../../components/ui/Select";
import { tauriInvokeAdapter } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AnchorSelect,
  ImageBatchTool,
  createImageExStore,
  type Anchor,
} from "../image-shared";

let store: QueueStore | null = null;

function getStore(): QueueStore {
  if (store === null) {
    store = createImageExStore();
  }
  return store;
}

/** Test hook: clears the module store so tests start from empty state. */
export function __resetImageCropStoreForTests(): void {
  store = null;
}

const ACCEPTED_EXTENSIONS = new Set([
  "png",
  "jpg",
  "jpeg",
  "webp",
  "gif",
  "tif",
  "tiff",
  "bmp",
  "ico",
  "svg",
]);

const RATIO_OPTIONS = [
  { value: "1:1", label: "1 : 1 (square)" },
  { value: "4:3", label: "4 : 3" },
  { value: "3:2", label: "3 : 2" },
  { value: "16:9", label: "16 : 9" },
  { value: "3:4", label: "3 : 4 (portrait)" },
  { value: "2:3", label: "2 : 3 (portrait)" },
  { value: "9:16", label: "9 : 16 (portrait)" },
] as const;

type RatioValue = (typeof RATIO_OPTIONS)[number]["value"];

interface CropSpec {
  mode: "free" | "aspect";
  x: number;
  y: number;
  width: number;
  height: number;
  aspectWidth: number;
  aspectHeight: number;
  anchor: Anchor;
}

function parseRatio(value: RatioValue): { width: number; height: number } {
  const [width, height] = value.split(":").map((part) => Number(part));
  return { width: width ?? 1, height: height ?? 1 };
}

export default function ImageCropPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [mode, setMode] = useState<"free" | "aspect">("free");
  const [x, setX] = useState("0");
  const [y, setY] = useState("0");
  const [width, setWidth] = useState("100");
  const [height, setHeight] = useState("100");
  const [ratio, setRatio] = useState<RatioValue>("1:1");
  const [anchor, setAnchor] = useState<Anchor>("center");
  const [firstPath, setFirstPath] = useState<string | null>(null);
  const [preview, setPreview] = useState<string | null>(null);

  useEffect(
    () =>
      queueStore.subscribe(() => {
        const next = queueStore.getState().rows[0]?.path ?? null;
        setFirstPath((current) => (current === next ? current : next));
      }),
    [queueStore],
  );

  const buildSpec = useCallback((): CropSpec | string => {
    if (mode === "aspect") {
      const parsed = parseRatio(ratio);
      return {
        mode,
        x: 0,
        y: 0,
        width: 100,
        height: 100,
        aspectWidth: parsed.width,
        aspectHeight: parsed.height,
        anchor,
      };
    }
    const values = [x, y, width, height].map((value) => Number(value));
    const [cropX, cropY, cropWidth, cropHeight] = values as [number, number, number, number];
    if (values.some((value) => !Number.isFinite(value))) {
      return "Crop values must be numbers";
    }
    if (cropX < 0 || cropY < 0 || cropWidth <= 0 || cropHeight <= 0) {
      return "X and Y must be ≥ 0; width and height must be greater than 0";
    }
    if (cropX + cropWidth > 100 || cropY + cropHeight > 100) {
      return "Crop must stay inside the image (x + width and y + height cannot exceed 100%)";
    }
    return {
      mode,
      x: cropX,
      y: cropY,
      width: cropWidth,
      height: cropHeight,
      aspectWidth: 1,
      aspectHeight: 1,
      anchor,
    };
  }, [anchor, height, mode, ratio, width, x, y]);

  // Real Rust preview of the crop result for the first queued image.
  useEffect(() => {
    if (firstPath === null) {
      setPreview(null);
      return;
    }
    const spec = buildSpec();
    if (typeof spec === "string") {
      setPreview(null);
      return;
    }
    let active = true;
    const timer = window.setTimeout(() => {
      void tauriInvokeAdapter("imageex_crop_preview", { path: firstPath, crop: spec })
        .then((result) => {
          if (active && typeof result === "string") setPreview(result);
        })
        .catch(() => {
          // Formats without a decoder (AVIF/HEIC) already fail honestly on
          // run; the preview simply stays empty here.
          if (active) setPreview(null);
        });
    }, 350);
    return () => {
      active = false;
      window.clearTimeout(timer);
    };
  }, [buildSpec, firstPath]);

  const buildArgs = useCallback(() => {
    const spec = buildSpec();
    if (typeof spec === "string") return spec;
    return { request: { op: "crop", crop: spec } };
  }, [buildSpec]);

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel="Add images"
      formatHint="PNG · JPEG · WebP · GIF · TIFF · BMP · ICO · SVG"
      acceptExtensions={ACCEPTED_EXTENSIONS}
      acceptMessage="That file type cannot be cropped"
      doneVerb="Cropped"
      actionName="Crop"
      actionProgressLabel="Cropping…"
      buildArgs={buildArgs}
      preview={
        preview !== null ? (
          <div className="image-preview-panel">
            <span className="preview-title">Crop preview · first image</span>
            <img
              className="image-preview"
              src={preview}
              alt="Preview of the crop result for the first queued image"
            />
          </div>
        ) : undefined
      }
      options={
        <div className="tool-options">
          <Select
            label="Crop mode"
            value={mode}
            options={[
              { value: "free", label: "Free rectangle" },
              { value: "aspect", label: "Fixed aspect ratio" },
            ]}
            onChange={(value) => setMode(value as "free" | "aspect")}
            hint={
              mode === "free"
                ? "Percentages of the source image, measured from the top-left corner."
                : "The largest centered rectangle with this ratio is kept."
            }
          />
          {mode === "free" ? (
            <div className="crop-grid">
              <TextInput label="X %" value={x} onChange={setX} />
              <TextInput label="Y %" value={y} onChange={setY} />
              <TextInput label="Width %" value={width} onChange={setWidth} />
              <TextInput label="Height %" value={height} onChange={setHeight} />
            </div>
          ) : (
            <>
              <Select
                label="Aspect ratio"
                value={ratio}
                options={RATIO_OPTIONS}
                onChange={(value) => setRatio(value as RatioValue)}
              />
              <AnchorSelect
                value={anchor}
                onChange={setAnchor}
                label="Placement"
                hint="Where the fixed-ratio rectangle sits inside the image."
              />
            </>
          )}
        </div>
      }
    />
  );
}
