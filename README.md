# OmniTools

Free, open-source, offline-first file utilities for Windows and Linux.
Everyday tools that run **entirely on your device** — no accounts, no uploads,
no telemetry. Drop your files in, get results out. Nothing ever leaves your
machine.

## Why OmniTools

Most "free" file tool websites are actually paywalls with ads, upload your
files to someone else's server, or bury one useful button under five popups.
OmniTools does the opposite:

- **100% local** — your files are processed on-device. No network requests.
- **Batch-first** — process one file or a hundred with the same flow.
- **Honest feedback** — real progress, real per-file errors when something
  fails. No fake spinners.
- **Keyboard-first** — a command palette (`Ctrl+K`) puts every tool one
  search away.
- **Open source (Apache-2.0)** — inspect the code, fork it, self-build it.

## What's inside

The suite is built milestone by milestone. Currently included:

| Tool | What it does |
|---|---|
| **File Hasher** | SHA-256 checksums for single files or whole batches, with a verify mode to confirm nothing got corrupted |
| **Image Converter** | Convert between PNG, JPEG, WebP, GIF, TIFF, ICO, BMP, and AVIF output, with resize, quality, and SVG rasterization — HEIC/HEIF and AVIF input are refused with a clear reason because no decoder is bundled |
| **Image Compress** | Shrink PNG, JPEG, and WebP locally, keeping the smaller of original and re-encoded bytes |
| **Image Crop** | Crop to a free rectangle or a fixed aspect ratio, with a real Rust-rendered preview |
| **Image Watermark** | Overlay text or an image stamp with opacity, size, margin, and nine anchor positions |
| **Metadata Inspector** | Read EXIF/XMP and file facts, then export copies with metadata removed |
| **Favicon Generator** | Turn a source image into a multi-size ICO (16/32/48/256 px, no upscaling) |
| **Base64 Conversion** | Encode images as data URIs or restore images from Base64 text |
| **Batch Rename** | Rename hundreds of files with preview, collision detection, and undo |
| **PDF Essentials** | Merge, split, extract, rotate, and reorder PDF pages |
| **PDF Advanced** | Metadata editing, text/HTML conversion, password protect/unlock, page numbers, watermarks, structural compression, and experimental repair |
| **Office → PDF** | Convert Word, Excel, PowerPoint, ODF, RTF, TXT, and HTML documents to PDF using a locally installed LibreOffice |
| **PDF → Word** | Convert text-based PDFs to Word documents with best-effort layout — scanned PDFs are refused with OCR guidance |
| **Audio Converter** | Convert between MP3, M4A, OGG, WAV, and FLAC locally with your installed FFmpeg |
| **Audio Compress** | Shrink audio with a lower bitrate and optional sample rate, keeping the container honest |
| **Audio Trim** | Cut a precise start/end range from audio, with real ffprobe durations shown before you trim |
| **Audio Metadata** | Inspect codec facts and ID3/Vorbis tags, then write title, artist, album, year, and more to every queued file |
| **Audio Extraction** | Pull the first audio track out of MP4, MKV, MOV, WebM, and other videos into any supported format |
| **Video Converter** | Convert MP4, MKV, MOV, AVI, and WebM locally with your installed FFmpeg, with quality and resolution caps that never upscale |
| **Video Compress** | Shrink videos to MP4 with a real FFmpeg re-encode, quality presets, and an optional resolution cap |
| **Video Trim** | Cut a precise start/end range, keeping the source container family (MOV stays MOV, MKV stays MKV, others become MP4) |
| **Video to GIF** | Turn a chosen range into an animated GIF with a real palette, 1–30 fps, and an optional width cap |
| **Frame Extraction** | Extract PNG or JPEG frames every N seconds or at exact ascending timestamps, saved as a folder of numbered images |
| **Video Metadata** | Read codecs, resolution, duration, streams, and embedded tags locally with ffprobe |

Office conversion uses a **LibreOffice installation already on your machine**;
OmniTools does not bundle or download it. Audio and video tools use the same
model: they call an **FFmpeg + ffprobe installation already on your machine**
and never bundle, download, or upload it. If either engine is missing, the
tool says so plainly instead of pretending to convert. Everything else runs
fully offline.

Everything ships with the same model: drag files in, watch each file's
status individually, and get a clear reason if one fails.

## Under the hood

- **Tauri 2** — a tiny native shell instead of a bundled Chromium
- **React + TypeScript (strict)** frontend
- **Rust** does all actual file processing
- Works offline after install; an optional update check would be **off by
  default** (not yet added)

## Building from source

```bash
npm install
npm run tauri dev      # run the desktop app in dev mode
npm run tauri build    # produce installers (MSI / NSIS)
npm test               # frontend unit tests
cargo test             # Rust tests (in src-tauri)
```

See [`docs/ADDING_A_TOOL.md`](docs/ADDING_A_TOOL.md) to add your own tool,
and [`PLAN.md`](PLAN.md) for the full roadmap.

---

## Roadmap

The suite continues milestone by milestone: developer/data converters,
archives, file and folder utilities, OCR, and production packaging. See
[`PLAN.md`](PLAN.md) for the full roadmap, acceptance criteria, and current
progress.
