import { useCallback, useMemo, useState } from "react";
import { Button } from "../../../components/ui/Button";
import { Select, TextInput } from "../../../components/ui/Select";
import { pickImageStamp } from "../../../shared/fs/invoke";
import type { QueueStore } from "../../../shared/queue/store";
import {
  AnchorSelect,
  ImageBatchTool,
  basenameOf,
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
export function __resetImageWatermarkStoreForTests(): void {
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

const HEX_COLOR = /^#?[0-9a-fA-F]{6}$/;

export default function ImageWatermarkPage() {
  const queueStore = useMemo(() => getStore(), []);
  const [kind, setKind] = useState<"text" | "image">("text");
  const [text, setText] = useState("");
  const [color, setColor] = useState("#FFFFFF");
  const [fontSizePercent, setFontSizePercent] = useState(5);
  const [opacity, setOpacity] = useState(60);
  const [marginPercent, setMarginPercent] = useState(3);
  const [position, setPosition] = useState<Anchor>("bottom_right");
  const [imagePath, setImagePath] = useState<string | null>(null);
  const [imageScalePercent, setImageScalePercent] = useState(20);

  const handlePickStamp = useCallback(async () => {
    const picked = await pickImageStamp();
    if (picked !== null) setImagePath(picked);
  }, []);

  const buildArgs = useCallback(() => {
    if (kind === "text") {
      const trimmed = text.trim();
      if (trimmed.length === 0) {
        return "Enter the watermark text";
      }
      if (!HEX_COLOR.test(color.trim())) {
        return "Watermark color must be a hex value such as #FFFFFF";
      }
      return {
        request: {
          op: "watermark",
          watermark: {
            kind,
            text: trimmed,
            fontSizePercent,
            color: color.trim(),
            opacity,
            position,
            marginPercent,
            imageScalePercent,
          },
        },
      };
    }
    if (imagePath === null) {
      return "Choose a watermark image first";
    }
    return {
      request: {
        op: "watermark",
        watermark: {
          kind,
          opacity,
          position,
          marginPercent,
          imagePath,
          imageScalePercent,
        },
      },
    };
  }, [
    color,
    fontSizePercent,
    imagePath,
    imageScalePercent,
    kind,
    marginPercent,
    opacity,
    position,
    text,
  ]);

  return (
    <ImageBatchTool
      store={queueStore}
      dropLabel="Add images"
      formatHint="PNG · JPEG · WebP · GIF · TIFF · BMP · ICO · SVG"
      acceptExtensions={ACCEPTED_EXTENSIONS}
      acceptMessage="That file type cannot be watermarked"
      doneVerb="Watermarked"
      actionName="Watermark"
      actionProgressLabel="Watermarking…"
      buildArgs={buildArgs}
      options={
        <div className="tool-options">
          <Select
            label="Watermark type"
            value={kind}
            options={[
              { value: "text", label: "Text" },
              { value: "image", label: "Image stamp" },
            ]}
            onChange={(value) => setKind(value as "text" | "image")}
          />
          {kind === "text" ? (
            <>
              <TextInput
                label="Watermark text"
                value={text}
                placeholder="e.g. © Your name"
                onChange={setText}
              />
              <TextInput
                label="Color"
                value={color}
                placeholder="#FFFFFF"
                onChange={setColor}
              />
              <div className="option-group">
                <div className="option-row">
                  <label className="option-label" htmlFor="watermark-font-size">
                    Text size
                  </label>
                  <input
                    id="watermark-font-size"
                    type="range"
                    min="1"
                    max="50"
                    value={fontSizePercent}
                    onChange={(event) => setFontSizePercent(Number(event.target.value))}
                  />
                  <span className="option-value">{fontSizePercent}%</span>
                </div>
                <span className="option-hint">
                  Percentage of the image&apos;s shorter side; text uses a system font.
                </span>
              </div>
            </>
          ) : (
            <div className="option-group">
              <div className="option-row">
                <Button size="sm" onClick={() => void handlePickStamp()}>
                  Choose watermark image
                </Button>
                <span className="option-hint">
                  {imagePath !== null
                    ? basenameOf(imagePath)
                    : "PNG or JPEG stamp with transparency supported"}
                </span>
              </div>
              <div className="option-row">
                <label className="option-label" htmlFor="watermark-image-scale">
                  Stamp size
                </label>
                <input
                  id="watermark-image-scale"
                  type="range"
                  min="1"
                  max="100"
                  value={imageScalePercent}
                  onChange={(event) => setImageScalePercent(Number(event.target.value))}
                />
                <span className="option-value">{imageScalePercent}%</span>
              </div>
            </div>
          )}
          <div className="option-group">
            <div className="option-row">
              <label className="option-label" htmlFor="watermark-opacity">
                Opacity
              </label>
              <input
                id="watermark-opacity"
                type="range"
                min="0"
                max="100"
                value={opacity}
                onChange={(event) => setOpacity(Number(event.target.value))}
              />
              <span className="option-value">{opacity}%</span>
            </div>
            <div className="option-row">
              <label className="option-label" htmlFor="watermark-margin">
                Margin
              </label>
              <input
                id="watermark-margin"
                type="range"
                min="0"
                max="50"
                value={marginPercent}
                onChange={(event) => setMarginPercent(Number(event.target.value))}
              />
              <span className="option-value">{marginPercent}%</span>
            </div>
          </div>
          <AnchorSelect value={position} onChange={setPosition} />
        </div>
      }
    />
  );
}
