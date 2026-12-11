/**
 * Typed frontend-to-Rust bridge. The web layer never touches the filesystem
 * directly — only through these invoke wrappers (AGENTS.md architecture rule).
 */
import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open, save } from "@tauri-apps/plugin-dialog";
import { parseToolError } from "./errors";

/** The minimal invoke surface the queue store depends on (mockable). */
export type QueueInvoke = (
  command: string,
  args?: Record<string, unknown>,
) => Promise<unknown>;

/** The minimal event-listen surface the queue store depends on (mockable). */
export type QueueListen = (
  event: string,
  handler: (payload: unknown) => void,
) => Promise<() => void>;

export const tauriInvokeAdapter: QueueInvoke = async (command, args) => {
  try {
    return (await tauriInvoke(command, args)) as unknown;
  } catch (error) {
    throw parseToolError(error);
  }
};

export const tauriListenAdapter: QueueListen = (event, handler) =>
  listen(event, (event) => handler(event.payload));

/**
 * Native multi-file selection. Returns absolute paths, or null when the
 * dialog was dismissed — dismissing must never enqueue rows.
 */
export async function pickFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose files to hash",
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Native multi-file selection for rename. Returns absolute paths, or null
 * when the dialog was dismissed — dismissing must never enqueue rows. */
export async function pickRenameFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose files to rename",
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Native save dialog for checksum export. Null = dismissed. */
export async function pickSaveDestination(): Promise<string | null> {
  return save({
    title: "Export checksums…",
    defaultPath: "checksums.txt",
    filters: [{ name: "Checksum file", extensions: ["txt"] }],
  });
}

/** Native directory selection for output destination. Null = dismissed. */
export async function pickDirectory(): Promise<string | null> {
  const selection = await open({
    directory: true,
    title: "Choose output folder",
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection[0] : selection;
}

/** Image filter offering the native dialog. `All files` stays selectable so
 * mislabeled or wrong-type files can still be picked — the tool then reports
 * them honestly instead of the OS silently hiding them. */
const IMAGE_FILTERS = [
  {
    name: "Images (PNG · JPEG · WebP · GIF · TIFF · BMP · ICO · AVIF · SVG)",
    extensions: [
      "png",
      "jpg",
      "jpeg",
      "webp",
      "gif",
      "tif",
      "tiff",
      "bmp",
      "ico",
      "avif",
      "svg",
      "heic",
      "heif",
    ],
  },
  { name: "All files", extensions: ["*"] },
];

/**
 * Native multi-image selection for image tools. Returns absolute paths, or
 * null when the dialog was dismissed.
 */
export async function pickImageFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose images",
    filters: IMAGE_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Text/Base64 selection for the Base64 decoder. */
const BASE64_FILTERS = [
  { name: "Base64 text", extensions: ["txt", "base64", "b64"] },
  { name: "All files", extensions: ["*"] },
];

/** Native multi-file selection for Base64 decoding. */
export async function pickBase64Files(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose Base64 text files",
    filters: BASE64_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Friendly save-filter names for staged outputs (falls back to `All files`). */
const IMAGE_SAVE_FILTER_NAMES: Record<string, string> = {
  png: "PNG image",
  jpg: "JPEG image",
  jpeg: "JPEG image",
  webp: "WebP image",
  gif: "GIF image",
  tif: "TIFF image",
  tiff: "TIFF image",
  ico: "ICO icon",
  bmp: "BMP image",
  avif: "AVIF image",
  svg: "SVG image",
  txt: "Text file",
};

/**
 * Native save dialog for a single converted image. `defaultName` is the
 * staged output name (e.g. `photo.png`) so the suggested file name matches
 * the actually-scheduled conversion. Null = dismissed.
 */
export async function pickImageDestination(defaultName: string): Promise<string | null> {
  const extension = defaultName.includes(".")
    ? defaultName.slice(defaultName.lastIndexOf(".") + 1).toLowerCase()
    : "";
  const filterName = IMAGE_SAVE_FILTER_NAMES[extension] ?? `${extension.toUpperCase()} file`;
  return save({
    title: "Save output…",
    defaultPath: defaultName,
    filters:
      extension !== ""
        ? [
            { name: filterName, extensions: [extension] },
            { name: "All files", extensions: ["*"] },
          ]
        : [{ name: "All files", extensions: ["*"] }],
  });
}

/** `All files` stays selectable so mislabeled files can still be picked —
 * the tool reports them honestly instead of the OS hiding them. */
const AUDIO_FILTERS = [
  {
    name: "Audio files (MP3 · WAV · OGG · FLAC · M4A · AAC · WMA · AIFF)",
    extensions: [
      "mp3",
      "wav",
      "ogg",
      "oga",
      "opus",
      "flac",
      "m4a",
      "m4b",
      "aac",
      "wma",
      "aiff",
      "aif",
      "alac",
      "mp2",
      "ac3",
      "amr",
    ],
  },
  { name: "All files", extensions: ["*"] },
];

/** Native multi-audio selection for the M10 audio tools. Returns absolute
 * paths, or null when the dialog was dismissed. */
export async function pickAudioFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose audio files",
    filters: AUDIO_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

const VIDEO_FILTERS = [
  {
    name: "Videos (MP4 · MKV · MOV · AVI · WebM · FLV · WMV · TS · 3GP)",
    extensions: [
      "mp4",
      "mkv",
      "mov",
      "avi",
      "webm",
      "flv",
      "wmv",
      "m4v",
      "ts",
      "mts",
      "m2ts",
      "3gp",
      "ogv",
    ],
  },
  { name: "All files", extensions: ["*"] },
];

/** Native multi-video selection for audio extraction. */
export async function pickVideoFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose videos",
    filters: VIDEO_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Friendly save-filter names for audio outputs. */
const AUDIO_SAVE_FILTER_NAMES: Record<string, string> = {
  mp3: "MP3 audio",
  wav: "WAV audio",
  ogg: "Ogg audio",
  opus: "Opus audio",
  flac: "FLAC audio",
  m4a: "M4A audio",
  m4b: "M4B audio",
  aac: "AAC audio",
  wma: "WMA audio",
  aiff: "AIFF audio",
  aif: "AIFF audio",
};

/**
 * Native save dialog for a single audio output. `defaultName` is the staged
 * output name, so the suggested file name matches what was produced.
 * Null = dismissed.
 */
export async function pickAudioDestination(defaultName: string): Promise<string | null> {
  const extension = defaultName.includes(".")
    ? defaultName.slice(defaultName.lastIndexOf(".") + 1).toLowerCase()
    : "";
  const filterName = AUDIO_SAVE_FILTER_NAMES[extension] ?? `${extension.toUpperCase()} audio`;
  return save({
    title: "Save audio…",
    defaultPath: defaultName,
    filters:
      extension !== ""
        ? [
            { name: filterName, extensions: [extension] },
            { name: "All files", extensions: ["*"] },
          ]
        : [{ name: "All files", extensions: ["*"] }],
  });
}

/** Friendly save-filter names for video outputs. */
const VIDEO_SAVE_FILTER_NAMES: Record<string, string> = {
  mp4: "MP4 video",
  mkv: "MKV video",
  mov: "MOV video",
  webm: "WebM video",
  avi: "AVI video",
  gif: "Animated GIF",
};

/**
 * Native save dialog for a single video output (including GIF). `defaultName`
 * is the staged output name, so the suggested file name matches what was
 * produced. Null = dismissed.
 */
export async function pickVideoDestination(defaultName: string): Promise<string | null> {
  const extension = defaultName.includes(".")
    ? defaultName.slice(defaultName.lastIndexOf(".") + 1).toLowerCase()
    : "";
  const filterName =
    VIDEO_SAVE_FILTER_NAMES[extension] ?? `${extension.toUpperCase()} file`;
  return save({
    title: "Save video…",
    defaultPath: defaultName,
    filters:
      extension !== ""
        ? [
            { name: filterName, extensions: [extension] },
            { name: "All files", extensions: ["*"] },
          ]
        : [{ name: "All files", extensions: ["*"] }],
  });
}

/** `All files` stays selectable so mislabeled files can still be picked —
 * the tool reports them honestly instead of the OS hiding them. */
const PDF_FILTERS = [
  { name: "PDF documents", extensions: ["pdf"] },
  { name: "All files", extensions: ["*"] },
];

/**
 * Native multi-PDF selection for page operations and merging. Returns
 * absolute paths, or null when the dialog was dismissed.
 */
export async function pickPdfFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose PDF files",
    filters: PDF_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/**
 * Native save dialog for a single processed PDF output. `defaultName` is the
 * staged output name so the suggested file name matches what was produced.
 * Null = dismissed.
 */
export async function pickPdfDestination(defaultName: string): Promise<string | null> {
  return save({
    title: "Save PDF…",
    defaultPath: defaultName,
    filters: PDF_FILTERS,
  });
}

/** Office formats accepted by LibreOffice for Office → PDF. Kept in sync with
 * the Rust `OFFICE_INPUT_EXTENSIONS` matrix. `All files` stays selectable so
 * mislabeled inputs can still be picked — the tool then rejects them honestly
 * instead of the OS silently hiding them. */
const OFFICE_FILTERS = [
  {
    name: "Office documents (Word · Excel · PowerPoint · ODF · RTF · TXT · HTML)",
    extensions: [
      "doc",
      "docx",
      "xls",
      "xlsx",
      "ppt",
      "pptx",
      "odt",
      "ods",
      "odp",
      "rtf",
      "txt",
      "html",
      "htm",
    ],
  },
  { name: "All files", extensions: ["*"] },
];

/**
 * Native multi-file selection for Office → PDF. Returns absolute paths, or
 * null when the dialog was dismissed.
 */
export async function pickOfficeFiles(): Promise<string[] | null> {
  const selection = await open({
    multiple: true,
    title: "Choose office documents",
    filters: OFFICE_FILTERS,
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? selection : [selection];
}

/** Document save-dialog filters keyed by the staged output's extension, so
 * PDF / Word / text / HTML conversions each propose a matching file type. */
const DOCUMENT_FILTER_NAMES: Record<string, string> = {
  pdf: "PDF documents",
  docx: "Word document",
  txt: "Text file",
  html: "HTML document",
};

/**
 * Generic save dialog for staged document outputs (PDF, text, HTML). The
 * filter follows the staged output's extension. Null = dismissed.
 */
export async function pickDocumentDestination(defaultName: string): Promise<string | null> {
  const extension = defaultName.includes(".")
    ? defaultName.slice(defaultName.lastIndexOf(".") + 1).toLowerCase()
    : "";
  const named = DOCUMENT_FILTER_NAMES[extension];
  const filters =
    extension !== "" && typeof named === "string"
      ? [
          { name: named, extensions: [extension] },
          { name: "All files", extensions: ["*"] },
        ]
      : [{ name: "All files", extensions: ["*"] }];
  return save({
    title: "Save document…",
    defaultPath: defaultName,
    filters,
  });
}

/**
 * Native single-file selection for the watermark stamp image (PNG/JPEG).
 * `All files` stays selectable so mislabeled files can still be picked —
 * the tool reports them honestly instead of the OS hiding them.
 * Null = dismissed (no image is chosen, nothing is queued).
 */
export async function pickImageStamp(): Promise<string | null> {
  const selection = await open({
    multiple: false,
    title: "Choose a watermark image",
    filters: [
      { name: "Images (PNG · JPEG)", extensions: ["png", "jpg", "jpeg"] },
      { name: "All files", extensions: ["*"] },
    ],
  });
  if (selection === null) return null;
  return Array.isArray(selection) ? (selection[0] ?? null) : selection;
}
