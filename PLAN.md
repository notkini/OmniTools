# OmniTools Desktop — Implementation Plan

> **Project name:** OmniTools Desktop
> **Status:** In progress — implemented milestone by milestone; see the Progress Tracker
> **Purpose:** The canonical implementation roadmap for the project
> **Rule:** Complete and verify milestones individually before moving to the next.

Free, open-source, offline-first desktop application for Windows and Linux. Built with Tauri 2 + React + TypeScript (strict) + Vite + Rust. The MVP ships **4 tools**, not 8 — reliability, design quality, and an extensible foundation come first. Feature expansion happens via a tool registry so every new tool is purely additive.

---

## Progress Tracker

| Milestone | Description | Status |
|---|---|---|
| 1 | Environment and project validation | **Complete** (2026-11-02) — verified: toolchain, scaffold, dev + HMR, MSI/NSIS build + install/launch test, clippy/test/fmt/build locally; CI green on `windows-latest` and `ubuntu-24.04` for `bb7c750` (run 41432176973, all steps success; earlier run 41319754505 also green) |
| 2 | Application shell and design system | **In progress** — implemented and verified at code level (all checks green, shell launches, token gate clean); visual polish review pending user confirmation |
| 3 | Universal search and tool registry | **Complete** (2026-11-02) — registry single source of truth; in-app hash router (React Router deliberately skipped: one flat destination level, documented in `src/app/router.ts`); Ctrl+K/Ctrl+P palette with ARIA combobox + keyboard flows; About registered as first tool entry; scratch-tool exercise verified (new tool = its folder + registry import only); 33 vitest tests + tsc + clippy/fmt/test + token gate green; dev launch + HMR verified. Recents/favorites deferred to M4 (fake with one registered entry) |
| 4 | First fully functional utility (File Hasher) | **Complete** (2026-11-02) — committed at `7334ecb`; verified locally: cargo test (46 passed), cargo clippy/fmt clean, npm test (55 passed), npm run build clean, tauri dev launches. |
| 5 | Additional MVP tools (Image Converter, Batch Rename, PDF Merge/Split) | **In progress** - Image Converter conversion-failure fixed (2026-11-03): root causes were IPC casing mismatches on both IPC directions (opts/args sent snake_case to camelCase serde/Tauri contracts and read back wrong), `staged_file_id` lookups pointing at non-existent files (staging rewritten to a per-batch registry), and a per-render queue store. Now: cargo test 76/76 (incl. a real-fixture matrix over `test-images/`: all 4 format directions, batch, resize bounding box, no-clobber dup names, invalid input, cancellation, save-verification), clippy/fmt clean, npm test 80/80, npm run build clean, tauri dev launches clean (dev launch + no-load errors verified; interactive UI walkthrough pending user pass). **Batch Rename implemented (2026-11-05):** rewritten `commands/rename.rs` on top of the pure planner — disk-occupied targets downgraded in dry run, dependency-ordered apply with temp-name cycle breaks (swaps/rotations), two-step case-only renames (real, not fake), immediate pre-mutation overwrite rechecks, session-only undo journal (reverse order, size-change guard, failed entries stay retryable). Frontend rebuilt (BatchRename/OperationBuilder/RenamePreview + tests) against the real wire contract: debounced stale-guarded preview, per-row skip by path, Apply adopts Rust-returned paths, Undo enabled only after a successful rename with a "lost on close" note; no Cancel control. Plans/preview never compute names in TypeScript. Verified: cargo test 127/127, clippy/fmt/check clean, npm test 102/102, npm run build clean, `tauri dev` smoke launch OK, registry slot + `docs/ADDING_A_TOOL.md` route doc corrected; multi-file rename/conflict/skip/undo/case-only behaviour exercised on Windows via on-disk Rust tests (UI interaction walkthrough pending user pass). PDF Merge/Split not started. |
| 6 | PDF Essentials (PDF Merge, Split, Extract, Rotate, Reorder, PDF↔Images) | **In progress — implemented and verified at code level (2026-11-06)**: `lopdf 0.47.0` engine added to `processing/pdfops.rs` (`pdf_batch` worker pool + `merge_pdfs` + range/order parsing, fixture PDFs generated in tests via lopdf, 26 Rust tests); `commands/pdf.rs` (`pdf_info`, `pdf_batch_files`, `pdf_cancel`, `pdf_merge`) registered in the shared staging/save flow (`save_converted`/`save_all_converted`/`discard_staged` reused; `job_cancels` made `pub(crate)`); frontend `pdf-essentials` tool in new "Documents" category (registry + `FileQueue` multi-output save buttons + queue-store `PdfOutcome` row passthrough). Verified: cargo test 155/155, clippy `-D warnings` clean, `cargo fmt --check` clean, npm test 121/121, `npm run build` clean. PDF↔Images remains gated on the pdfium evaluation (Section 6.4) — not implemented; pdfium binary licence/size still unconfirmed. UI interaction walkthrough pending user pass. |
| 7 | Advanced PDF Tools | **In progress — implemented and verified at code level (2026-11-09)**: all nine tools shipped on `lopdf 0.47.0` (`processing/pdfops.rs` — `Metadata`, `Convert` (Text/HTML, native text only, never OCR), `Protect` (AES-256 V5/R6 per the upstream `encrypt.rs` recipe; empty owner password falls back to user password), `Unlock` (password-supplied only, no cracking), `PageNumbers`, `Watermark` (text/image, visual positions with `/Rotate` compensation, shared indirect resources), `Compress` (structural only, real sizes incl. honest no-gain), `Repair` (experimental, copy-first)) + `pdf_read_metadata` command (encrypted flag surfaced, not an error). Frontend `src/features/tools/pdf-advanced/` ("PDF Advanced", Documents) on `ToolWorkspace`/queue store/shared save flow; new `pickDocumentDestination`/`pickImageStamp` wrappers. Passwords never logged/echoed/persisted. Verified: cargo test 182/182 lib, clippy/fmt clean, npm test 144/144, `npm run build` clean. pdfium evaluation (Section 6.4) still pending — not triggered (no render-based feature shipped); UI interaction walkthrough pending user pass. |
| 8 | Office and Document Conversion | **In progress — implemented and verified at code level (2026-12-10)**: two direction-grouped tools (`office-to-pdf`, `pdf-to-word`) on `processing/docconv.rs` + `commands/docs.rs`. Runtime-detected system LibreOffice (no bundle, no Cargo dependency): `OMNITOOLS_SOFFICE_PATH` override, PATH scan, standard install dirs, `--version` probe. Sequential batch (LibreOffice profile locking), per-job isolated profile + copied input, 180 s timeout and process kill on cancel, collision-safe output stems, output validation (PDF page count via `lopdf`, DOCX `PK` archive signature). PDF→Word refuses scanned/image-only PDFs with OCR guidance and never OCRs silently; layout is labelled best-effort. Frontend `src/features/tools/docs-convert/` registers both tools on `ToolWorkspace`, the queue store, and the shared save flow, with a real engine-status banner. Verified: cargo test 197/197, clippy `-D warnings` clean, `cargo fmt --check` clean, npm test 150/150, `npm run build` clean. **LibreOffice is not installed on the dev machine, so real end-to-end conversion is still unverified** — the Rust matrix uses an injectable fake engine. Bundling remains deferred; licence review recorded in `NOTICE`. |
| 9 | Advanced Image Tools | **In progress — implemented and verified at code level (2026-12-11)**: seven tool groups shipped — Image Converter+ (PNG/JPEG/WebP/GIF/TIFF/ICO/BMP/AVIF output, SVG input), Image Compress, Crop, Watermark, Metadata Inspector, Favicon Generator, Base64 Conversion — on `processing/imaging.rs` + new `processing/imageops.rs` and `commands/imageex.rs`. Shared `ImageBatchTool` reuses `ToolWorkspace`, the queue store, staging, and the existing save/save-all/discard flow. Metadata strip is byte-level (JPEG/PNG/WebP; pixels + ICC preserved); animated/multi-page inputs are rejected before decode. Deviations recorded below: `oxipng` replaced by pure-Rust PNG re-encoding (MSVC libdeflate build friction); HEIC decode not bundled (libheif LGPL-3.0); AVIF decode not bundled (no dav1d/mp4parse), AVIF encode works; SVG is input-only. Licence audit: all new crates MIT/Apache-2.0/BSD-3/BSD-2 (resvg/usvg Apache-2.0 OR MIT, tiny-skia BSD-3-Clause). Verified: cargo test 222/222, clippy `-D warnings` clean, `cargo fmt --check` clean, npm test 174/174, `npm run build` clean. UI interaction walkthrough pending user pass. |
| 10 | Audio Tools | **In progress — implemented and verified at code level (2026-12-11)**: five tools shipped (Audio Converter, Audio Compress, Audio Trim, Audio Metadata, Audio Extraction) on `processing/audio.rs` + `commands/audio.rs`, driven by a **runtime-detected system FFmpeg + ffprobe** (no bundle, no download, no Cargo dependency): `OMNITOOLS_FFMPEG_PATH` override, PATH scan, standard install dirs, `-version` probe. Shared `processing/exec.rs` provides timeout + real process-kill cancellation (also reused by M8). Outputs stage through the shared save flow; metadata values are read via ffprobe JSON and written with `-c copy`; extract maps `0:a:0` from videos. Missing FFmpeg = honest banner, disabled action, per-file errors. Verified on a machine with FFmpeg 9.0.1: `cargo test --lib` 245/245 (23 audio tests incl. real WAV→FLAC, trim, tag round-trip and MP4→WAV extraction), clippy `-D warnings` clean, `cargo fmt --check` clean, `npm test` 200/200, `npm run build` clean. UI interaction walkthrough pending user pass. |
| 11 | Video Tools | **In progress — implemented and verified at code level (2026-12-11)**: six tools shipped (Video Converter, Video Compress, Video Trim, Video to GIF, Frame Extraction, Video Metadata) on `processing/video.rs` + `commands/video.rs`, driven by the same **runtime-detected system FFmpeg + ffprobe** as M10 (no bundle, no download, no Cargo dependency; shared discovery/probe extracted to `processing/ffmpeg.rs`). MP4/MKV/MOV (H.264+AAC), WebM (VP9+Opus), AVI (MPEG-4+MP3); quality CRF/q presets; resolution caps never upscale. Trim preserves the source family, compress always outputs MP4, GIF uses palettegen/paletteuse, frames support intervals or exact ascending timestamps and save as a uniquely named folder via `video_save_frames`. Audio Extraction is shared with M10 and not duplicated. Missing FFmpeg = honest banner, disabled action, per-file errors. Verified on a machine with FFmpeg 9.0.1: `cargo test --lib` 285/285 (40 video-focused tests incl. real-FFmpeg convert/compress/trim/GIF/frames/metadata E2E and frame-save tests), clippy `-D warnings` clean, `cargo fmt --check` clean, `npm test` 212/212, `npm run build` clean. UI interaction walkthrough pending user pass. |
| 12 | Developer and Data Converters | **Planned** — not implemented. |
| 13 | Archive Tools | **Planned** — not implemented. |
| 14 | File and Folder Utilities | **Planned** — not implemented. |
| 15 | Text and Productivity | **Planned** — not implemented. |
| 16 | Font and E-book Tools | **Planned** — not implemented. |
| 17 | OCR | **Planned** — not implemented. |
| 18 | Advanced Processing Infrastructure | **Planned** — not implemented. |
| 19 | Settings and Personalization | **Planned** — not implemented. |
| 20 | Production Release | **Planned** — not implemented. Absorbs the release-preparation work previously slotted at the old M6 (licence audit, hardening, packaging, release workflow, documentation) — none of it started. |

---

## Implementation Rules

1. Read `PLAN.md` before starting a new milestone.
2. Implement only the currently approved milestone.
3. Do not start future milestones without explicit approval.
4. Run relevant tests and build checks before declaring a milestone complete.
5. Update `PLAN.md` when implementation decisions change, recording why.
6. Never claim a feature works unless it has been implemented and verified.
7. Prefer small, reviewable changes over large, unrelated code changes.
8. Preserve the established minimal, polished design direction (Section 4).
9. Do not add telemetry, mandatory cloud services, or unnecessary network requests.
10. Check dependency licences before adding new dependencies.
11. Roadmap-only milestones (status **Planned**) are not implemented work — never mark anything complete based on the roadmap alone.

---

## Table of contents

1. [Environment findings](#1-environment-findings)
2. [Recommended technical architecture](#2-recommended-technical-architecture)
3. [Proposed folder structure](#3-proposed-folder-structure)
4. [Design-system specification](#4-design-system-specification)
5. [MVP feature comparison and final selection](#5-mvp-feature-comparison-and-final-selection)
6. [Dependency and licence considerations](#6-dependency-and-licence-considerations)
7. [Competitive differentiation](#7-competitive-differentiation)
8. [Milestone-by-milestone implementation plan](#8-milestone-by-milestone-implementation-plan)
9. [Testing strategy](#9-testing-strategy)
10. [Major risks and mitigations](#10-major-risks-and-mitigations)
11. [Release preparation (Milestone 20)](#11-release-preparation-milestone-20)
12. [Definition of done — Milestone 1](#12-definition-of-done--milestone-1)
13. [Recommended first implementation task](#13-recommended-first-implementation-task)

---

## 1. Environment findings

Workspace inspected before planning: `C:\Users\Aditya\Desktop\OmniTools` was **empty** — greenfield project. Environment verified:

| Component | Status |
|---|---|
| Rust | ✅ 1.99.1 stable, `x86_64-pc-windows-msvc` target — installed but **not on PATH** (lives in `~\.cargo\bin`) |
| Node.js | ✅ 24.12.0 |
| npm | ✅ 11.6.2 |
| Git | ✅ 2.51.0 |
| WebView2 Runtime | ✅ 156.0 (Tauri's Windows requirement, already satisfied) |
| Workspace | Empty directory (before `PLAN.md`) |

Note: web search was unavailable when this plan was drafted, so version numbers come from current knowledge and must be confirmed at Milestone 1 — the scaffolding step pulls latest stable versions automatically, so this is safe.

---

## 2. Recommended technical architecture

### 2.1 Stack evaluation — approved, with conditions

| Layer | Choice | Assessment |
|---|---|---|
| Shell | **Tauri 2.x** (latest stable in the 2.x line) | Correct choice. Produces a native-sized binary using the OS webview (WebView2 on Windows, WebKitGTK on Linux) instead of a bundled ~150 MB Chromium. Strong IPC, security model (capabilities/permissions), bundlers for NSIS/MSI/AppImage/deb/rpm, and a stable v2 plugin API. |
| UI | **React 19** + React Router (or TanStack Router) | Mature, large ecosystem, well-established patterns for lazy-loaded tool modules. |
| Language | **TypeScript 5.x, `"strict": true`** plus `noUncheckedIndexedAccess` | Non-negotiable for a registry-driven app where most plug-in safety comes from types. |
| Bundler | **Vite 7.x** | Standard for Tauri 2 templates; instant HMR keeps the AI-assisted loop fast. Works fine with Node 24. |
| Native | **Rust stable (1.99)**, `cargo` for everything native | Processing logic lives here: filesystem, hashing, image codecs, PDF. Testable without spawning the UI. |
| Pkg manager | **npm** | Fine. pnpm would save disk but adds friction with Tauri tooling for no real benefit here. |

**Conditions / compatible-version notes (verify at Milestone 1):**

- `@tauri-apps/cli` and `@tauri-apps/api` must be on the **same 2.x line**; mixing a v1 CLI with a v2 core is the #1 Tauri error.
- Tauri 2 plugins (dialog, fs, opener, updater) are versioned `^2` and must match core.
- Rust crates (`image`, `lopdf`, `sha2`, `walkdir`) were chosen partly for pure-Rust status — see Section 6.

**Windows-first appropriateness:** Excellent. The MSVC toolchain and WebView2 runtime are already present on this machine. Tauri's Windows story is its most mature; NSIS installer out of the box; no system dependencies beyond WebView2 (which the MSI/NSIS bootstrapper installs automatically on machines missing it).

**Linux distribution:** Architecturally sound, with one rule to accept: **you cannot cross-compile Tauri Linux binaries from Windows.** Linux builds (AppImage/deb/rpm) must be produced on Linux — a GitHub Actions `ubuntu-24.04` job solves this cleanly. Linux runtime needs standard `apt` packages (`webkit2gtk-4.1`, `libappindicator`, etc.) — documented in CI and CONTRIBUTING. Consequence: **run a minimal Linux CI build by Milestone 2 at the latest** so Linux breakage surfaces early, not at release time.

### 2.2 Runtime architecture

```
┌─────────────────────── WebView (React/TS) ───────────────────────┐
│  Tool Registry (single source of truth)                          │
│      → Sidebar / Home grid / Command palette / Router            │
│  Tool modules (lazy-loaded per tool: UI + option schema)         │
│  Shared UI kit (ToolWorkspace template, FileDropzone, …)         │
│  Processing queue store (hand-rolled store.ts, `useSyncExternalStore`): batches, per-file state,      │
│      progress events, output-folder policy                       │
└────────────────────────── Tauri IPC ─────────────────────────────┘
┌────────────────────── Rust core (src-tauri) ─────────────────────┐
│  commands/: image.rs · hash.rs · rename.rs · pdf.rs              │
│      each command = thin IO shell over pure logic functions      │
│  processing/: pure, unit-tested transforms                       │
│  paths.rs: scoped path validation, output-folder resolution        │
└──────────────────────────────────────────────────────────────────┘
```

Key rules:

- **All file mutation happens in Rust.** The web layer never writes files itself; it invokes commands. This gives one place for error mapping and one place to eventually sandbox/audit.
- **Every Rust command is a thin shell** over pure functions in `processing/` that take paths/bytes and return result types. Pure functions carry the unit tests.
- **Long-running work emits progress events** (per file + per batch) so the UI queue can render real, honest progress.
- **One batch queue model shared by all tools** — this is the UX differentiator (Section 7) and avoids each tool reinventing job state.
- **External engines (LibreOffice, pdfium, Tesseract, FFmpeg) are never core dependencies** — LibreOffice and FFmpeg are detected as system installs, while heavyweight model/codec packs stay opt-in with consent. See Section 6.4. The core installer stays small and fully offline.

### 2.3 Tauri capabilities (permissions) — safe by default

- `core:window:default`, `core:event:default`.
- `dialog:allow-open` / `dialog:allow-save` (user-driven picks only — never programmatic browsing of arbitrary paths from the web layer).
- `fs` scoped: since the **Rust side** does the actual reads/writes via `std::fs` (Rust is not subject to the webview sandbox), the frontend needs only what it truly uses (e.g., `path` plugin, `opener` to reveal output in Explorer).
- Explicitly **not** granted: `http` (no fetch plugins), `shell` beyond `opener:reveal-item` + `opener:open-url` for the release page.
- Document in README: *"OmniTools performs zero network requests; the only outbound network action is an optional update check."* The update checker is an optional setting, **off by default** in the MVP.

---

## 3. Proposed folder structure

Monorepo-lite: one Tauri app. Flat and boring on purpose. The frontend layout was revised to a feature-oriented structure before Milestone 2 — see `docs/decisions/0002-frontend-structure.md`; directories appear only when real content exists, so futures listed below are the approved end-state.

```
OmniTools/
├─ .github/
│  ├─ workflows/
│  │  ├─ ci.yml              # fmt + clippy + tsc + vitest + cargo test, win + linux
│  │  └─ release.yml         # tauri-action → NSIS/MSI, AppImage/deb/rpm
│  ├─ ISSUE_TEMPLATE/
│  │  ├─ bug_report.yml
│  │  ├─ tool_request.yml    # "propose a new tool" template
│  │  └─ config.yml
│  ├─ CONTRIBUTING.md
│  └─ PULL_REQUEST_TEMPLATE.md
├─ LICENSE                    # Apache-2.0
├─ NOTICE                     # dependency licence inventory (generated + curated)
├─ README.md                  # privacy/offline statement up top
├─ docs/
│  ├─ ADDING_A_TOOL.md        # the contract any new tool must satisfy
│  ├─ PRIVACY.md              # exact network-behaviour statement
│  └─ decisions/              # short ADRs (Markdown) for key choices
├─ src/                       # React/TypeScript (feature-oriented, ADR 0002)
│  ├─ main.tsx                # SINGLE entry point; StrictMode; theme boot
│  ├─ app/                    # application shell only (owns nothing tool-specific)
│  │  ├─ App.tsx              # root component + co-located App.css
│  │  ├─ Sidebar.tsx
│  │  ├─ TopBar.tsx           # palette trigger, tool title, back
│  │  ├─ ThemeProvider.tsx    # light/dark/system; persists
│  │  └─ router.ts            # maps tool registry → Router, lazy imports (hash router)
│  ├─ components/             # generic presentational components, no business logic
│  │  ├─ ui/                  # primitives: Button, IconButton, Kbd, Select, Tooltip…
│  │  │  └─ ToolWorkspace.tsx # THE reusable tool page template (dropzone/queue/options/actions)
│  │  └─ feedback/            # Toast, ProgressBar, inline per-file errors, EmptyState
│  ├─ features/               # vertical slices, each self-contained
│  │  ├─ tool-registry/       # ToolDefinition types + registry.ts (drives nav, search, home, routes)
│  │  ├─ search/              # command palette (CommandPalette.tsx) + fuzzy matcher
│  │  ├─ tools/               # one folder per tool (about, file-hash, image-convert, batch-rename)
│  │  │  ├─ file-hash/
│  │  │  │  ├─ manifest.ts    # ToolDefinition (id, name, category, icon, keywords, accepts, route)
│  │  │  │  ├─ HashTool.tsx   # workspace UI composed from components/ui + feedback
│  │  │  │  └─ index.ts       # re-export
│  │  │  ├─ image-convert/
│  │  │  ├─ batch-rename/
│  │  │  └─ about/
│  │  │     └─ pdf-*/         # PDF tool family (merge, split, extract, rotate, reorder, …) — planned, not yet created
│  ├─ services/               # typed invoke() wrappers over Rust commands (fs, dialogs, events)
│  ├─ shared/                 # hooks/, utils/, types/, constants/ — non-UI code only
│  │  └─ queue/               # shared batch queue store (hand-rolled, zero deps): run, cancel, progress events (store.ts)
│  ├─ assets/                 # bundled static images (vite-env.d.ts stays at src/ root)
│  └─ styles/
│     ├─ tokens.css           # design tokens (CSS variables)
│     ├─ base.css
│     └─ index.css
├─ src-tauri/
│  ├─ Cargo.toml
│  ├─ tauri.conf.json         # capabilities, bundle config, updater (disabled in MVP)
│  ├─ capabilities/default.json
│  ├─ icons/                  # squared assets; `tauri icon` generates all
│  └─ src/
│     ├─ main.rs              # builder, plugins, invoke handlers
│     ├─ commands/
│     │  ├─ mod.rs
│     │  ├─ hash.rs           # compute_sha256, verify
│     │  ├─ image.rs          # convert, resize, compress (per-file)
│     │  ├─ rename.rs         # plan_rename (dry run) + apply_rename (+ undo)
│     │  └─ pdf.rs            # PDF page/merge commands (pdf_info, pdf_batch_files, pdf_cancel, pdf_merge)
│     ├─ processing/          # PURE functions ← every unit test lives here
│     │  ├─ batching.rs       # queue batching helpers
│     │  ├─ hashing.rs        # streaming SHA-256
│     │  ├─ imaging.rs        # image decode/encode/resize
│     │  ├─ mod.rs
│     │  ├─ renaming.rs       # rename planner: collisions, pattern engine
│     │  └─ pdfops.rs         # PDF page operations + merge via lopdf (M6)
│     ├─ error.rs             # serializable AppError model (IPC error codes)
│     └─ paths.rs             # path validation (traversal, symlink escape rejection)
├─ tests/
│  └─ fixtures/README.md      # explains how fixtures are generated deterministically
├─ .gitignore                 # node_modules, target/, dist/, src-tauri/gen, *.local
├─ package.json
├─ tsconfig.json              # strict, noUncheckedIndexedAccess, bundler resolution
├─ vite.config.ts
└─ index.html
```

### How a new tool is added (the contract, validated by M3/M4)

1. Create `src/features/tools/<id>/manifest.ts` implementing `ToolDefinition` — the registry does the rest (sidebar, search, home grid, route).
2. Create the tool UI by composing `ToolWorkspace` + shared file/queue components — no shell edits, no router edits.
3. If native processing is needed: add a `processing/*.rs` pure module + tests, then a thin command in `commands/*.rs`, and list it in the one `invoke_handler` array.
4. Nothing existing is touched except that array and `registry.ts`'s import line. `docs/ADDING_A_TOOL.md` codifies this, and a CI check (grep-based lint asserting every `src/tools/*` has a manifest) keeps it honest.

---

## 4. Design-system specification

**Direction:** quiet, dense-but-airy, monochrome-with-one-accent. The quality bar comes from **consistency and typography**, not decoration. Linear's reference points: calm surfaces, hairline borders, keyboard-native behaviour. Raycast's: the command palette as the spine, tight controls with generous whitespace, motion that explains rather than decorates.

### 4.1 Layout

```
┌────────────── Sidebar (232px, collapsible to 56px) ─┬── Main ─────────────────────┐
│  [logo wordmark]                                    │  TopBar (44px):             │
│  [search — opens palette · Ctrl K]                  │   back · tool title · ⋯     │
│  ───────────────                                    │─────────────────────────────│
│  Home                                               │                             │
│  Favorites ★                                        │   ToolWorkspace (below)     │
│  ─ Images                                           │                             │
│    Convert, Resize…                                 │                             │
│  ─ Documents                                        │                             │
│  ─ Files                                            │                             │
│  ─ ─────                                            │┌───────────────────────────┐│
│    Settings                                         ││  status bar (28px, when a ││
│  [collapse]                                         ││  batch ran): N ok · M err ││
└─────────────────────────────────────────────────────┴┴───────────────────────────┘┘
```

- Sidebar is `position: fixed`; content scrolls independently. Max content width ~960px for the tool workspace, centered; left-aligned when a queue demands width.
- **Command palette (Ctrl+K or Ctrl+P):** fuzzy match over the registry (tool names, category words, keywords), plus quick actions ("toggle theme", "open output folder", "quit"). Arrow keys + Enter. This is the spine of keyboard navigation; every tool is reachable in ≤2 keystrokes.

### 4.2 The tool workspace template (single most important reusable UI)

Every tool renders inside `ToolWorkspace` with the same regions — no tool may invent its own layout:

```
┌ Dropzone (when queue empty) ───── "Drop images or click to browse" ───┐
│   · accepted formats listed quietly beneath ("JPG · PNG · WebP · …")  │
└──────────────────────────────────────────────────────────────────────┘
[ FileQueue  ]  rows: icon · name · in-size → out-size · status
[ Options    ]  a right-side or below-queue panel; only tools' real options
[ Action bar ]  primary "Convert 12 files →" + output-location control
```

- **Output policy (default: "next to source")**: output beside originals with the new extension (`photo.jpg → photo.webp`), with a per-batch override to any chosen folder, and a Settings default. Avoids copy-litter (`-1.jpg` duplicates) while staying obvious.
- Convenience action in the status bar after success: **"Show in folder"** (single item) / "Open output folder" (batches).

### 4.3 Tokens (CSS custom properties in `tokens.css`)

**Color — light**

| Token | Value |
|---|---|
| `--bg` | `#fafafa` |
| `--surface` | `#ffffff` |
| `--surface-2` | `#f4f4f5` |
| `--border` | `#e5e5e5` (1px hairlines everywhere) |
| `--text` | `#171717` |
| `--text-2` | `#6f6f78` |
| accent | **one** deep indigo `#4f46e5` OR teal `#0d9488` — pick one |

The accent is used only for primary buttons, focus, and progress; everything else stays neutral.

**Color — dark** (authored, not auto-inverted): `--bg: #101012`, `--surface: #17171a`, `--border: #26262b`, `--text: #ededf0`. Borders lighten, shadows disappear, borders carry the structure.

- **Danger** `#dc2626` / **success** `#16a34a` used only in queue states and toasts.
- Theme via `[data-theme]` attribute + `color-scheme`; transitions 120ms; system-follow option.
- **Typography:** Inter (bundled, variable, `font-feature-settings: "tnum"` for sizes/hashes) or pure system stack (`Segoe UI Variable`, SF, Roboto) to avoid webfont weight — decide at M2; recommendation: system stack first, Inter as optional polish. Sizes: 13px base UI, 20px tool titles, 24px home wordmark region; line-height 1.45; hierarchy via size + weight, never via colour alone.
- **Spacing:** 4px scale (4/8/12/16/24/32/48). Sections separated by whitespace + hairlines, not cards.
- **Radius:** 6px controls, 10px dropzone/palette; no pill-heavy design; borders do the work.
- **Elevation:** light theme = `0 1px 2px rgba(0,0,0,.05)` max; dark theme = no shadows, surface-step contrast instead.
- **Icons:** lucide-react, 16px inline / 20px sidebar, stroke-width 1.75. No emojis, ever, anywhere.
- **Motion:** 100–140ms ease-out for hovers/focus, 180ms for palette in/out, queue rows animate in at 120ms stagger capped at 8 rows. `prefers-reduced-motion: reduce` disables all non-essential movement.

### 4.4 States (authored, not leftover)

- **Empty:** dropzone shows the accepted formats and a keyboard hint.
- **Loading:** per-file indeterminate → determinate progress with file counts, top-level `aria-busy`.
- **Success:** quiet toast — "Converted 12 files · 8.4 MB → 3.1 MB · Show in folder".
- **Error:** **inline per-file** in the queue row (red status + hover tooltip with the message), plus a summary line. No blocking modal errors mid-batch; the batch continues and reports honestly.

### 4.5 Anti-patterns (explicit build gates)

- No glassmorphism / backdrop-blur.
- No more than one gradient (zero preferred).
- No decorative cards with fake dashboard stats.
- No 999px-radius pills for structural elements.
- No fake loading skeletons for instant local operations.
- No emoji.
- No placeholder features that do nothing.

---

## 5. MVP feature comparison and final selection

| # | Tool | Native deps | Difficulty | Testing burden | Cross-platform issues | Notes |
|---|---|---|---|---|---|---|
| 1 | **Image conversion** | `image` crate (+ `libwebp-sys` if lossy WebP) | Medium | Low–medium (fixture images, per-format pixel assertions) | Minimal; lossy WebP pulls a small C build (BSD-3, fine) | Extensions must never be swapped; real transcodes only |
| 2 | **Image resize** | `image` (Lanczos3) | Easy | Low | None | Fold into the same tool as #1 |
| 3 | **SHA-256 hashing** | `sha2` (pure Rust) | Easy | Low (streaming chunks, known vectors) | None | Ideal first tool — proves the whole pipeline with trivial native code |
| 4 | **Batch rename** | std only | Easy–medium | High (planner: collisions, case-only renames on Windows, ordering) | Windows case-insensitivity edge cases; undo journal | Pure planner logic = great test target |
| 5 | **PDF merge** | `lopdf` (pure Rust, MIT) | Medium | Medium–high (real-world malformed PDF corpus) | None | lopdf fails honestly on exotic PDFs; surface clear per-file errors |
| 6 | **PDF split** | `lopdf` | Medium | Medium–high | None | Same story as #5; page-range selection UI |
| 7 | Image compression | `image` + `oxipng` for PNG; quality sliders for JPEG/WebP | Medium (overlaps #1) | Medium | Same as #1 | **Fold into converter** as a quality option (JPEG/WebP) and "optimize" for PNG |
| 8 | **PDF compression** | would need `pdfium` (C, Apache-2.0) or heavy stream surgery | Hard | High | Binary size +3–5 MB; fragile on odd PDFs | **Defer.** Real compression = recompressing embedded image streams or rasterization; too much for MVP |

### Final MVP scope (4 tools)

1. **File Hasher** (SHA-256, + compare two files / paste expected hash) — Milestone 4
2. **Image Converter** (PNG/JPEG/WebP + resize + JPEG/WebP quality & PNG optimization — candidate #7 collapsed into it) — Milestone 5
3. **Batch Rename** (patterns: prefix/suffix, numbering, case ops, extension ops; live preview with conflict highlighting; undo) — Milestone 5
4. **PDF tools: Merge** first; **Split** ships in the same milestone if merge lands cleanly, else moves to post-MVP — Milestone 5

Explicitly deferred (roadmap, Section 7): PDF compression, standalone compression tool, audio/video, archives, OCR.

**Why not all eight:** candidates 1+2+7 share one pipeline, #8 is the worst risk/reward in the list, and shipping 8 tools means 8 untested surfaces at once. Shipping 4 well-tested tools that share infrastructure proves the architecture — the stated success criterion of the first release.

**Roadmap update (2026-11-05):** PDF Merge/Split did not ship in M5 and are carried forward into **M6 PDF Essentials** (Section 8). Nothing in this section is marked complete beyond what was verified in M1–M5.

---

## 6. Dependency and licence considerations

Our code: **Apache-2.0**, subject to dependency compatibility (Apache-2.0 is compatible with MIT/BSD/Apache; incompatible with GPL-only and encumbered licences).

### Rust side (all safe, mostly pure Rust)

| Crate | Licence | Note |
|---|---|---|
| `image` | MIT / Apache-2.0 | Decode/encode PNG/JPEG/GIF/BMP/TIFF; WebP **encode is lossless-only** in current versions |
| `libwebp-sys` | libwebp is **BSD-3** | For lossy WebP; C lib compiled via `cc` on MSVC — works, small; adds a C toolchain step to builds |
| `oxipng` | MIT | PNG optimization for the compression side |
| `lopdf` | MIT, pure Rust | Merge/split/extract/rotate/reorder. Known limitation: exotic PDFs (XFA, unusual optimizers) can fail — handled as per-file errors, never a crash |
| `sha2` / `digest` | MIT / Apache-2.0 | Streaming SHA-256 |
| `serde`, `serde_json` | MIT / Apache-2.0 | **In the tree** — wire contracts and config serialization |
| `lopdf` (transitive) | MIT / Apache-2.0 | Brings `chrono`, `brotli-decompressor`, RustCrypto primitives — all MIT/Apache/BSD families, verified by licence scan 2026-11-06 |
| `walkdir`, `rayon`, `thiserror` | MIT / Apache-2.0 | **Planned, not added** — batch parallelism is hand-rolled worker pools, error codes are a hand-written `error.rs`; only rip these in if a milestone genuinely needs them (PLAN §2.1 condition notes) |

**Avoid:** Poppler/cpp bindings (GPL), MuPDF (AGPL), any GPL-family PDF library. `pdfium-render` + the `pdfium` binary (Apache-2.0) is the sanctioned heavyweight for Phase 2 (render/extract/compress) — Apache-2.0 binary, +4–5 MB, vendored per-platform.

### Frontend (all MIT/ISC/Apache-friendly)

**Shipped:** react, react-dom, lucide-react, vite, typescript, vitest.
**Table-stack alternatives deliberately not added:** zustand (queue store is hand-rolled, zero deps), react-router / TanStack Router (in-app hash router is hand-rolled — one flat destination level).

- Keep UI component libraries to a minimum — the design system wants its own primitives (Section 4); use Radix primitives (MIT) if a11y-heavy pieces (popup/dialog) are needed.
- **Webfont policy:** system stack avoids shipping fonts (licensing + size); if Inter is chosen later it is OFL — fine, +~300 KB.

### External engines and optional feature packs (M6–M17)

| Engine | Purpose (milestone) | Licence | Status |
|---|---|---|---|
| **LibreOffice headless** | Office↔PDF conversion (M8) | MPL-2.0 | **Detected system install (M8, code-level 2026-12-10).** Never bundled and never linked: discovery checks `OMNITOOLS_SOFFICE_PATH`, `PATH`, then standard install dirs, with a `--version` probe. Licence review recorded in `NOTICE`; MPL-2.0 is outside the preferred permissive set, so any future bundling still requires explicit approval. |
| **PDFium** (`pdfium-render`) | Advanced PDF render/extract/compress (M6/M7) | Apache-2.0 | Sanctioned heavyweight; +4–5 MB binary, vendored per-platform. Evaluation gate before M6 render features (PDF→JPG/PNG, Images→PDF). |
| **Tesseract** | OCR (M17) | Apache-2.0 + traineddata language-model downloads | Opt-in feature pack with explicit user consent; models downloaded on demand; never in core or MVP. |
| **FFmpeg** | Audio/video processing (M10/M11) | LGPL/GPL builds | **System install detected at runtime (M10, code-level 2026-12-11).** Never bundled, downloaded, or linked: discovery checks `OMNITOOLS_FFMPEG_PATH`, `PATH`, then standard install dirs, probing both `ffmpeg` and `ffprobe` with `-version`. Missing engine = honest banner + disabled action, never a fake result. Licence review recorded in `NOTICE`. Core installer stays small; M11 inherits the same model. |
| **Archive libs** (`zip`, `tar`, `flate2`, `sevenz-rust`) | Archive tools (M13) | MIT / Apache-2.0 (pure Rust preferred) | Pure-Rust crates first; 7-Zip external binary possible subject to audit. **RAR/unRAR: licence is not OSI-approved — do not integrate.** Additional formats subject to licence review. |

### Tooling and enforcement

- `cargo-deny` (MIT) enforcing an allow/deny licence list in CI: allow MIT / Apache-2.0 / BSD-* / ISC / Unicode; deny GPL / AGPL / unknown. MPL-2.0 (LibreOffice) requires explicit review before any CI allow-list addition.
- npm licence check via a lightweight script (e.g., `license-checker` or manual review of the short dependency tree). Output: generated `NOTICE` additions reviewed per release. Both wired to CI as gates.

### Security / offline

- All processing is local; no fetch plugins granted in capabilities; no telemetry (no analytics at all — documented in `docs/PRIVACY.md`).
- Rust `std::fs` + a path-validation module (`paths.rs`) rejects symlink escapes and out-of-roots writes; behaviour is deterministic.
- Updater disabled by default.

---

## 7. Competitive differentiation

Reference competitor: **MiniMax Converter** (broad tool count, web-centric origins). We will not compete on feature count — the registry architecture makes feature count cheap to match over time, but it cannot be the launch story. Credible hypotheses, each with its validation signal:

| # | Hypothesis | Concrete plan | How we'd know it's working |
|---|---|---|---|
| 1 | Privacy transparency is a deciding factor for desktop tools | README + in-app Privacy panel listing every capability the app has and every network call (zero by default); visible "works fully offline" badge in About | Issue/PR chatter citing privacy; user interviews |
| 2 | Consistency beats breadth | One ToolWorkspace template, one queue, one error model app-wide — tools *feel* like one product | Qualitative feedback; churn between tools vs the rival's mixed web UI |
| 3 | Keyboard-first attracts power users | Ctrl+K palette drives everything; full keyboard flows for every tool including rename preview | Palette usage telemetry (local-only, opt-in stats in settings, default off) |
| 4 | Batch UX is poorly served everywhere | First-class queue with per-file status, bounded parallel workers, honest progress, one shared model so every tool gets it free | GitHub issues tagged "batch" going to zero |
| 5 | Easy install and a portable option | NSIS + MSI + portable .exe zip for Windows; AppImage/deb/rpm for Linux; signed once infra is stable | Download numbers and issue volume around install |
| 6 | Extensible open ecosystem | `ADDING_A_TOOL.md` + "tool request" issue template; tools are self-contained modules; later: third-party local tool manifests (post-MVP) | External PRs landing tool modules; RFC discussions |
| 7 | Reliability of output (no silently corrupted conversions) | Per-file success/failure with reason, deterministic tests on fixture corpora, "verify" mode in the Hasher | Bug reports as a % of tool usage; user trust quotes |

Explicitly *avoided* differentiation: fake progress bars, cloud-sync upsell, accounts, ads, "AI everything" — none of it belongs in the MVP, and half of it poisons the trust positioning.

### Future roadmap (post-MVP phases)

- **Document tools:** more PDF ops (reorder pages, rotate, extract text/images via `pdfium-render`), plain-text/CSV utilities. DOCX/ODF processing in pure Rust is weak — flag as needing careful dependency selection.
- **Advanced image operations:** crop, watermarking, format additions (AVIF via `ravif`), metadata inspector.
- **Audio/video:** **FFmpeg** (external executable). M10 uses a runtime-detected **system installation** (no bundle, no download, no Cargo dependency) and M11 inherits the same model; any future bundling/download-on-demand remains deferred and would need explicit licence review.
- **Archive utilities:** zip via pure Rust (`zip` crate) first; 7z/rar need external tools or encumbered libraries — **unrar's licence is not OSI-approved; avoid**; treat 7-Zip integration as an external-binary decision.
- **OCR (optional advanced feature):** Tesseract (Apache-2.0) + language model downloads, or onnxruntime + model downloads — an explicit opt-in "feature pack" with consent; never in MVP.
- **Third-party tool manifests:** local, opt-in extensibility after the built-in contract is proven.

Rule of thumb: features requiring large dependencies, external executables, or model downloads become **opt-in feature packs** with explicit consent and documentation, keeping the core install small and fully offline.

---

## 8. Milestone-by-milestone implementation plan

### Milestone 1 — Environment & project validation (est. 0.5–1 session)

**Status: Complete** (2026-11-02). See Progress Tracker row 1 for verified evidence. No changes.

### Milestone 2 — Application shell & design system (est. 1–2 sessions)

**Status: In progress.** See Progress Tracker row 2. Implemented and verified at code level; visual polish review pending user confirmation. No changes.

### Milestone 3 — Tool registry, routing, universal search (est. 1 session)

**Status: Complete** (2026-11-02). See Progress Tracker row 3 for verified evidence. No changes.

### Milestone 4 — First fully functional utility: File Hasher (est. 1–2 sessions)

**Status: Complete** (2026-11-02), committed at `7334ecb`. See Progress Tracker row 4. No changes.

### Milestone 5 — Additional MVP tools (est. 3–5 sessions)

**Status: In progress.** Image Converter and Batch Rename implemented and verified (see Progress Tracker row 5). PDF Merge/Split not started — carried into M6.

Order: Image Converter → Batch Rename → PDF Merge → (optionally) PDF Split.

**1) Image Converter (convert + resize + quality/compress option)**

- `processing/imaging.rs`: decode via the `image` crate (PNG/JPEG/WEBP/GIF/BMP/TIFF in), encode out (PNG/JPEG/WebP). Resize via `imageops::resize` (Lanczos3) only when dimensions are requested; EXIF orientation handled; **strip metadata by default, checkbox to keep** (privacy story; document it).
- `commands/image.rs`: per-file `convert_one(in, out, opts)`; batch orchestration reuses the M4 queue; progress + per-file errors.
- UI: format select, quality slider (0–100, JPEG/WebP), optional resize (width/height presets, "longest side", keep aspect), PNG optimize toggle (`oxipng`), keep-metadata toggle, output naming (`photo.webp` beside source or chosen folder).
- Tests: round-trip pixel assertions on tiny fixtures (32×32 solid colour, gradient, alpha) — generated in Rust tests rather than committing binaries; per-format EXIF-strip verification; resize dimension correctness incl. odd aspect ratios.
- **WebP lossy decision gate:** try `libwebp-sys` early in a throwaway build; if MSVC C-build friction appears, ship WebP-lossless only and note the limit — do not block the milestone.

**2) Batch Rename**

- `processing/renaming.rs` — **pure planner**: `plan(operations, inputs) -> Vec<RenameOp> { from, to, kind: ok | conflict | unchanged }`. Operations: prefix/suffix, replace/find, numbering (start, step, padding), case transforms (UPPER/lower/Title), extension ops, pattern tokens (`{n}`, `{date}`, `{orig}`).
- `commands/rename.rs`: `plan_rename` (dry run) and `apply_rename` with an **undo journal** (in-memory + optional `.omni-undo` file in the target dir); collision detection (including case-only collisions **specific to Windows** — renaming `A.txt` ↔ `a.txt` needs a two-step swap); invalid-character sanitization per platform; reserved names (`CON`, `NUL`) on Windows.
- UI: file list, operation builder (stacked, reorderable), **live preview table** (old → new, conflicts red with reasons and "skip" toggles), Apply + Undo.
- Tests: the crown jewel — enumerate planner edge cases: collisions, duplicate targets, empty results, unicode names, Windows-reserved names, case swaps, sorted-order stability; undo restores exactly.

**3) PDF Merge (and Split if confident)** — not started; carried into M6. `commands/pdf.rs` and `processing/pdfops.rs` placeholders exist in the Section 3 folder structure.

- `processing/pdfops.rs` via `lopdf`: `merge(files) -> merged path`; per-file failure modes mapped to honest errors (encrypted, corrupt, unsupported) without aborting the batch (skip + report).
- `commands/pdf.rs`; UI with drag-to-reorder file list; quality of life: show per-file page counts (needs `lopdf` page read; fallback "unknown" without failing the row).
- Split: page ranges (`1-3,5,8-`), extract-to-separate-files toggle.
- Tests: generate simple multi-page PDFs in tests via `lopdf` itself or committed minimal fixtures; merge produces the correct page count and opens in a viewer; split boundaries exact.
- **Licence note:** `lopdf` is MIT — clean. Never pull GPL-family PDF libs (e.g., Poppler).

**Verification (each tool):** fixture-based Rust tests; per-tool CI run on both OSes; manual test on Windows 11; the "adding-a-tool cost" audit — confirm each new tool touched only its own folder + `registry.ts` + command registration.

**Acceptance:** Image Converter and Batch Rename delivered end-to-end in both themes, honest state machines everywhere, per-file errors with reasons, undo works, CI matrix green, `docs/ADDING_A_TOOL.md` updated with lessons learned. PDF Merge/Split deferred to M6 — not part of M5 acceptance.

**Risks:** lopdf edge failures on real-world PDFs (mitigate: explicit per-file errors + curated test corpus; an optional `pdfium-render` fallback planned for Phase 2); WebP lossy C-build friction (feature-gate it); scope creep via "one more small option" (fence: options not in the spec wait for post-MVP, tracked in issues); Tauri `fs` capability misconfiguration (test on Linux CI as we go).

---

### Milestone 6 — PDF Essentials

**Goal:** Ship native PDF page operations (merge, split, extract, rotate, reorder) with `lopdf`; evaluate render-based conversions (PDF→JPG/PNG, Images→PDF) against the pdfium feasibility gate.

**Status:** In progress — page operations implemented and verified at code level (2026-11-06), user-approved build session. PDF↔Images stays gated on the pdfium evaluation (Section 6.4), which has not been run: the pdfium native binary's licence/size cannot be confirmed from Cargo metadata alone, so no render-based work has started. Encrypted (password-protected) PDFs are rejected with an honest per-file `invalid_input` error — lopdf loads empty-password docs but saves would corrupt, so explicit refusal is the safe honest policy.

**Delivered (2026-11-06):** `processing/pdfops.rs` — `PdfOp` wire model (`{"op":"split|extract|rotate|reorder",…}`), `pdf_batch` (bounded worker pool, cancel checkpoints, per-file outcomes), `merge_pdfs` (ordered append with object-id remapping, `skipInvalidSoftly` toggle reporting `skipped` honestly), range/order parsing validated per file against real page counts; fixture PDFs generated in tests through lopdf itself (no committed binaries). `commands/pdf.rs` — `pdf_info` / `pdf_batch_files` / `pdf_cancel` / `pdf_merge`, thin shells registered on the existing shared staging + save flow. Frontend — `pdf-essentials` tool (new "Documents" registry category), one workspace with an operation selector; merge keeps its own ordered list; split/extract/rotate/reorder run through the shared queue store with per-output save buttons; queue store extended with the `PdfOutcome` row contract.

**Verified:** `cargo test` 155/155 (26 pdfops tests incl. wire-shape, cancel, collision and corrupt/encrypted-input honesty), `cargo clippy --all-targets -- -D warnings` clean, `cargo fmt --check` clean, `npm test` 121/121 (19 pdf-essentials tests), `npm run build` clean. Zero `unwrap()` in command paths. **Pending user pass: interactive UI walkthrough; CI matrix not re-run this session; nothing committed.**

**Tools (PDF tool family — one registry category "Documents"; grouped by capability, not one tool per format pair):**

1. **PDF Merge** — combine multiple PDFs; drag-to-reorder input files; per-file page counts (`lopdf` page read, fallback "unknown" without failing the row).
2. **PDF Split** — page ranges (`1-3,5,8-`), per-page or per-range output files; exact boundary verification.
3. **PDF Extract** — extract selected pages into a new PDF; text extraction for native-text PDFs; image extraction where `lopdf` supports it.
4. **PDF Rotate** — rotate pages by 90°/180°/270°; 360° round-trip must be identity.
5. **PDF Reorder** — drag/drop page reordering within a single document.
6. **PDF ↔ Images** — PDF to JPG/PNG and Images to PDF. **Rendering required:** `lopdf` cannot render pages, so this is gated on the pdfium evaluation (Section 6.4). If pdfium is not cleared, this tool ships in M7 or is dropped with an honest note — never faked.

**Technical notes:**

- `processing/pdfops.rs` via `lopdf` (MIT, pure Rust): `merge(files)`, `split(file, ranges)`, `extract(file, pages)`, `rotate(file, pages, degrees)`, `reorder(file, order)`.
- Encrypted, corrupt, or exotic PDFs → per-file honest errors; the batch never aborts and never crashes.
- All commands are thin shells over pure functions; unit tests in `processing/pdfops.rs`.
- Grouped UI: one PDF workspace with an operation selector (merge/split/extract/rotate/reorder/convert) rather than six separate registry entries.

**Files:** `src-tauri/src/commands/pdf.rs`, `src-tauri/src/processing/pdfops.rs`, `src/features/tools/pdf-*/manifest.ts` + UI.

**Verification:** fixture PDFs generated in tests via `lopdf` or committed minimal binaries; merge produces correct page count and opens in a viewer; split boundaries exact; rotate 360 = identity; corrupt/encrypted inputs yield per-file errors with reasons and a completed batch for the rest.

**Acceptance:** merge/split/extract/rotate/reorder usable end-to-end in both themes; CI matrix green on Windows + Linux; zero `unwrap()` in command paths; pdfium evaluation documented (go/no-go) before any render-based work.

**Risks:** `lopdf` fails on exotic real-world PDFs (mitigation: per-file errors, curated corpus); render features blocked if pdfium licence/size review fails (mitigation: honest deferral, no fake previews).

---

### Milestone 7 — Advanced PDF Tools

**Status: Implemented and verified at code level (2026-11-09).** All nine capabilities shipped on `lopdf 0.47.0` (pure Rust, MIT) — pdfium was **not needed** because every feature was realized with object/content-stream surgery; the pdfium evaluation (Section 6.4) therefore remains pending, as planned, and no render-based work exists to gate.

- **Engine:** `processing/pdfops.rs` extended with the M7 wire model (`PdfOp` variants: `Metadata`, `Convert`, `Protect`, `Unlock`, `PageNumbers`, `Watermark`, `Compress`, `Repair`) on the same `pdf_batch` worker pool as M6 — per-file honest errors, cancellation checkpoints, staged temp outputs.
- **Metadata:** read-only inspector (`pdf_read_metadata` → `PdfMetadataView`, encrypted flag surfaced instead of an error) + per-file edit form; PDF date syntax (`D:`-forms) validated fully in Rust (including leap years); UTF-16BE text-string encoding for non-ASCII values.
- **Convert:** PDF → Text/HTML from the native text layer only; pages without text are explicitly marked (never OCR'd — M17 gate respected); 8 MB output safety limit.
- **Password Protect:** AES-256 (PDF 2.0, revision 6) via lopdf V5 encryption following the upstream `encrypt.rs` recipe exactly (random 32-byte FEK, trailer `/ID` ensured). Empty owner password falls back to the user password per PDF 2.0, so permission restrictions cannot be bypassed. Passwords are never logged, echoed, or persisted anywhere.
- **Authorized Unlock:** decryption only with a user-supplied password; non-encrypted and passwordless inputs are rejected honestly. The locked original is never modified.
- **Page Numbers / Watermark:** content-stream stamps through shared indirect resources (`/OmniTools-F1` font, `/OmniTools-G1` ExtGState, `/OmniTools-I1` XObject) — no duplicate objects on shared dictionaries; positions are visual with `/Rotate` compensation; text uses the standard Helvetica font and rejects non-WinAnsi characters explicitly. Image stamps embed PNG/JPEG as XObjects (aspect-ratio-scaled; no alpha flattening).
- **Compress:** structural only (object pruning, stream recompression, object/xref streams). Real before/after sizes are reported, including an honest "no savings" label. No image downsampling — that would need pdfium, deferred.
- **Repair: experimental**, copy-first (original never touched in place); label states exactly what was done, including "clean load, verified copy" for healthy files.
- **Frontend:** `src/features/tools/pdf-advanced/` ("PDF Advanced" in Documents) reusing `ToolWorkspace`, the queue store, and the shared staged-output save flow; two new picker wrappers (`pickDocumentDestination`, `pickImageStamp`) in `src/shared/fs/invoke.ts`.
- **Verified:** cargo test 182/182 lib tests (27 new M7 kernels: wire shapes, dates, WinAnsi, metadata round-trip, convert text/HTML, protect/unlock incl. wrong-password rejection without leaking the password, page numbers, watermark text/rotated/image/bad-inputs, compress with real sizes, repair healthy/garbage/broken-xref, read_metadata); `cargo fmt --check` clean; `cargo clippy --all-targets -- -D warnings` clean; npm test 144/144 (23 new tests incl. password-leak UI assertions); `npm run build` clean.
- **Known limitations (honest):** compress is structural-only; convert output is text-flow fidelity, not layout; stamps are WinAnsi-only; image watermarks don't embed alpha; repair is experimental; no OCR.

**Goal:** Advanced PDF manipulation and text extraction, gated on pdfium where rendering is needed.

**Tools:**

1. **PDF Compress** — stream recompression and/or image downsampling. Candidate implementation via pdfium; pure-`lopdf` stream surgery as fallback with honest limits.
2. **Metadata Inspector** — read (and optionally edit via `lopdf`) PDF metadata: title, author, subject, creator, producer, creation/modification dates.
3. **Password Protect** — encrypt a PDF with a user-supplied password (`lopdf` encryption support is limited — evaluate before promising).
4. **Authorized Unlock** — remove password protection **only with a known owner/user password**. No cracking, no DRM circumvention; UI states "only documents you are authorized to unlock".
5. **Watermark** — text/image stamp on pages. Rendering-dependent → pdfium candidate; content-stream injection as fallback.
6. **Page Numbers** — stamp page numbers; same rendering considerations as Watermark.
7. **Repair experiments** — best-effort tolerance mode for damaged PDFs. **Labeled experimental:** writes to a copy, never in-place without user consent, no data-loss promises.
8. **PDF to Text** — extract the native text layer. **Native text PDFs only.** Scanned/image-only PDFs are routed to the M17 OCR path and never OCR'd silently.
9. **PDF to HTML** — native text flow into HTML. Same native-vs-scanned distinction as PDF to Text.

**Technical notes:** pdfium (Apache-2.0, +4–5 MB vendored binary) is the sanctioned engine for render-dependent features (compress quality, watermark, page numbers). Distinguish native-text PDFs from scanned PDFs in the UI; scanned documents require OCR consent (M17).

**Files:** `commands/pdf.rs` additions, `processing/pdfops.rs`, potential `commands/pdfium.rs` shell, `src/features/tools/pdf-*/`.

**Verification:** metadata round-trip assertions; encrypt/decrypt with known password; watermark/page-number placement on fixture pages; corrupt-input repair attempts never destroy the source (copy-first).

**Acceptance:** every tool reports honest per-file errors; experimental repair marked as such in UI; pdfium binary size documented in NOTICE.

**Risks:** PDF→DOCX-class reconstruction limits do not apply here (no DOCX in this milestone); pdfium vendoring adds ~4–5 MB per platform — size budget review required.

---

### Milestone 8 — Office and Document Conversion

**Goal:** Convert office documents to and from PDF, grouped by conversion direction — **one tool per direction, never one tool per format pair.**

**Status:** In progress — implemented and verified at code level (2026-12-10). LibreOffice is detected from a system installation and is never bundled. The dev machine has no LibreOffice, so real end-to-end conversion on Windows/Linux is still pending; the Rust suite exercises the full batch pipeline with an injectable fake engine.

**Tools:**

1. **Office → PDF** — Word (.docx/.doc), Excel (.xlsx/.xls), PowerPoint (.pptx/.ppt), ODT/ODS/ODP, RTF, TXT, HTML → PDF.
2. **PDF → Office** — PDF → Word (advanced); PDF → XLSX/PPTX (advanced, later — not implemented).

**Delivered (2026-12-10):**

- `processing/docconv.rs` — pure `DocOp` wire model (`office_to_pdf`, `pdf_to_word`), engine abstraction (`ConversionInvoker`) so tests need no real LibreOffice, sequential batch runner with cancellation checkpoints, per-file outcomes, hooks, and staged outputs.
- Engine discovery — `OMNITOOLS_SOFFICE_PATH` (authoritative when set), `PATH`, standard Windows/Linux install dirs; every candidate must pass a `--version` probe. Missing engine is returned as structured `DocEngineInfo`, never a crash.
- Execution — `soffice --headless --norestore --invisible …` with a unique `-env:UserInstallation` profile per job, copied input under a collision-safe stem, 180-second timeout, process kill on cancel, and work-directory cleanup on every exit path. Sequential because LibreOffice locks its profile.
- Output validation — Office→PDF must load via `lopdf` with page count > 0; PDF→DOCX must carry the `PK` ZIP signature. A reported engine success with a missing/invalid output becomes an honest per-file failure.
- PDF→Word policy — native text layer only. Scanned/image-only PDFs are refused with explicit OCR guidance; layout reconstruction is labelled best-effort in the UI. No OCR, no fidelity promise, no silent data invention.
- `commands/docs.rs` — `docs_engine_info`, `docs_batch_files`, `docs_cancel`; reuses the shared `StagingManager` / `save_converted` / `save_all_converted` / `discard_staged` flow and `job_cancels`.
- Frontend `src/features/tools/docs-convert/` — two registry tools (“Office → PDF”, “PDF → Word”) sharing one batch page; real engine banner with retry, per-file queue statuses, PDF page counts, per-output and save-all document dialogs, and the `docx` save filter.

**Verification (real results, 2026-12-10):**

- `cargo test` — **197 passed, 0 failed**. The document suite covers the full format matrix, collision-safe stems, argument construction (including the `writer_pdf_import` filter), valid-PDF and PK-DOCX output checks, missing-output honesty, engine failure, scanned-PDF refusal (engine never invoked), unsupported extensions, cancellation, hook counts, and the exact serialized wire shape.
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo fmt --check` — clean.
- `npm test` — **150 passed, 0 failed** (6 new document-conversion UI tests).
- `npm run build` (tsc strict + Vite) — clean.
- **Not yet verified:** a real LibreOffice conversion end-to-end on either OS. LibreOffice is absent from the dev machine and CI does not install it. This remains the milestone’s open acceptance item.

**Files:** `src-tauri/src/processing/docconv.rs`, `src-tauri/src/commands/docs.rs`, `src/features/tools/docs-convert/` (`DocsConvert.tsx` + two manifests/wrappers + tests), registry and `src/shared/fs/invoke.ts` additions.

**Acceptance:** Office → PDF usable end-to-end on both OSes (where LibreOffice is available) — **pending real-engine verification**; unsupported/missing engine → honest error, no crash — **met and unit-tested**; licence review recorded in `NOTICE` — **met**.

**Risks:** LibreOffice version drift changes output quality (mitigation: best-effort messaging, sample corpus when a real engine is available); MPL-2.0 blocks bundling (mitigation: detect system install, never link or ship binaries); Linux headless installs need LibreOffice runtime dependencies in environments that expect conversion to work.

---

### Milestone 9 — Advanced Image Tools (implemented)

**Goal:** Expand image format support and image-specific operations beyond the M5 converter.

**Status: In progress — implemented and verified at code level (2026-12-11), UI walkthrough pending user confirmation.** All seven tool groups are built on `processing/imaging.rs` + `processing/imageops.rs`: Image Converter+ (PNG/JPEG/WebP/GIF/TIFF/ICO/BMP/AVIF output, SVG input), Image Compress, Crop, Watermark, Metadata Inspector, Favicon Generator, and Base64 Conversion. The converter keeps its original page; the six new tools share `ImageBatchTool`, `ToolWorkspace`, the queue store, staging, and the existing save/save-all/discard flow. New commands are `imageex_batch_files`, `image_metadata`, and `imageex_crop_preview`; no new save commands or Tauri capabilities were added.

**Tools (grouped):**

1. **Image Converter+** — add HEIC, SVG, AVIF, ICO, TIFF, GIF, WebP (read/write where codecs allow). SVG is vector→raster at a chosen resolution.
2. **Image Compress** — quality sliders + lossless optimize (PNG via `oxipng`).
3. **Crop** — free/aspect-ratio crop with preview.
4. **Watermark** — text/image overlay.
5. **Metadata Inspector** — EXIF/XMP read; strip-or-keep toggle (privacy story from M5).
6. **Favicon Generator** — multi-size ICO from a source PNG (16/32/48/…).
7. **Base64 Conversion** — encode/decode image ↔ Base64 data URI.

**Technical notes:** Base `image` crate covers PNG/JPEG/GIF/BMP/TIFF decode; WebP encode is lossless-only currently (lossy needs `libwebp-sys` C build, BSD-3); AVIF via `ravif` (C lib — licence check); HEIC via `libheif` (C — licence check). Audit each codec crate/sys dep before adding; prefer pure-Rust where adequate. Metadata strip default-on, keep opt-in (carry M5 privacy rule).

**Implementation notes (2026-12-11):**
- `oxipng` was evaluated and rejected: its `libdeflate-sys` C build fails under the default MSVC C mode without injected C11/atomics flags. PNG lossless optimize is a pure-Rust `png` re-encode (High compression, Adaptive filter) that publishes the smaller of original/re-encoded bytes — real sizes, no fake "optimized" claim.
- HEIC/HEIF is not supported: `libheif` is LGPL-3.0 and is not bundled. AVIF input is also unsupported because `image`'s AVIF decoder requires dav1d/mp4parse, which are not bundled; AVIF output uses the bundled `ravif` encoder. Both directions produce explicit per-file errors instead of corrupt output.
- SVG is input-only (resvg/usvg, rasterized at a user-chosen width or natural size). Animated WebP/APNG/GIF and multi-page TIFF are rejected before pixel decoding.
- Metadata stripping is byte-level for JPEG/PNG/WebP so pixels and the ICC profile are untouched; EXIF/XMP/GPS/IPTC and PNG text chunks are removed.
- Favicon output contains 16/32/48/256 px entries, never upscales a smaller source, and refuses to clobber an existing file.

**Files:** `processing/imaging.rs` extensions, `commands/image.rs`, `src/features/tools/image-*/`.

**Verification:** per-format decode/encode round-trips on generated fixtures; EXIF strip verification; crop dimension correctness; favicon ICO multi-size validity.

**Acceptance:** all listed formats handled honestly (unsupported codec → clear per-file error, never silent corruption); CI green both OSes; new crates pass `cargo-deny`.

**Verified (2026-12-11):** `cargo test` 222/222 (includes SVG rasterization at natural/requested width, GIF/TIFF/BMP round-trips, animated-GIF rejection, AVIF/HEIC error messages, AVIF encode brand, PNG metadata inspection, WebP EXIF prefix, favicon sizing/no-clobber, Base64 round-trip, cancel checkpoints); `cargo clippy --all-targets -- -D warnings` clean; `cargo fmt --check` clean; `npm test` 174/174; `npm run build` clean. Real interactive UI walkthrough is still pending user confirmation. `cargo-deny` is not yet configured (scheduled for Milestone 20); licences were audited from each crate's manifest and recorded in `NOTICE`.

**Risks:** C-toolchain friction for `libwebp-sys`/`ravif`/`libheif` on MSVC (mitigation: feature-gate, fall back to formats the pure-Rust `image` crate supports); SVG rasterization resolution choice exposed to user.

---

### Milestone 10 — Audio Tools (implemented)

**Goal:** Audio format conversion, compression, trimming, metadata editing, and audio extraction from video.

**Engine decision:** FFmpeg is used as an **external executable detected at runtime**, following the M8 LibreOffice pattern. OmniTools never bundles, downloads, or links FFmpeg/ffprobe, and no Cargo dependency wraps it. Discovery order is `OMNITOOLS_FFMPEG_PATH` (authoritative when set), `PATH`, then standard install locations; both `ffmpeg` and `ffprobe` must pass a `-version` probe. A missing engine produces a structured `AudioEngineInfo` and an honest banner with a retry action; the rest of the app is unaffected.

**Tools (all five shipped):**

1. **Audio Converter** — MP3 (`libmp3lame`), M4A (`aac`), OGG (`libvorbis`), WAV (`pcm_s16le`), FLAC (`flac`); the first audio stream is kept and video/subtitle/data streams are dropped.
2. **Audio Compress** — 32–320 kbps target plus optional 8–192 kHz resample. Container rule: MP3→MP3, OGG/Opus→OGG, M4A/AAC→M4A, everything else→MP3 (the only honest way to shrink lossless or unsupported sources without pretending). Default 128 kbps.
3. **Audio Trim** — shared start/end range in seconds, frame-accurate re-encode, source container preserved, `-trimmed` suffix. Real ffprobe durations are shown on idle rows; an end beyond a file simply stops at the real end, and an impossible range is rejected per file.
4. **Audio Metadata** — ffprobe JSON reads format/codec/duration/bitrate/sample rate/channels and ID3/Vorbis-style tags; tag writes use `-c copy -map 0 -map_metadata 0` plus explicit `-metadata` pairs (an empty field clears that tag). Writable containers: MP3, OGG/OGA/Opus, FLAC, M4A/M4B, WAV; others are rejected with conversion guidance. Values apply to every queued file, prefilled once from the first readable file.
5. **Audio Extraction** — video inputs only (MP4, MKV, MOV, AVI, WebM, FLV, WMV, TS, 3GP…), maps `0:a:0`, and writes any supported lossy/lossless output. Videos without an audio stream fail per file with FFmpeg's reason.

**Implementation notes (2026-12-11):**

- `processing/exec.rs` — shared process runner (`run_command`, `hidden_command`, `stderr_tail`) with a 180-second timeout, real process kill on cancel, capture-to-file for ffprobe JSON, a bounded stderr tail, and a hidden console on Windows. `docconv.rs` was refactored onto it with M8 behavior preserved.
- `processing/audio.rs` — pure, unit-tested core: engine discovery/probe, request validation (bitrate 32–320 kbps, sample rate 8000–192000 Hz, ordered trim range), exact FFmpeg argument builders, ffprobe parsing, output planning, staging outcomes, metadata inspection, and the sequential batch runner with cancellation checkpoints.
- `commands/audio.rs` — thin shells: `audio_engine_info`, `audio_batch_files`, `audio_metadata`, `audio_cancel`. Progress payloads carry `outputPath`, input/output sizes, format, and `durationSeconds` (null when ffprobe cannot report one). The shared `StagingManager`, `save_converted`, `save_all_converted`, and `discard_staged` flow is reused unchanged; no new Tauri capabilities were added.
- Frontend `src/features/tools/audio-shared/` — one `AudioBatchTool` workspace (engine banner, queue filtering, progress, staged saves, clear/discard) plus shared `AudioFormatFields`; five thin pages/manifests in `audio-convert`, `audio-compress`, `audio-trim`, `audio-metadata`, `audio-extract`. `FileQueue` now shows format and duration independently, and the queue store reconciles audio outcomes without fabricating image dimensions.

**Files:** `src-tauri/src/processing/exec.rs`, `src-tauri/src/processing/audio.rs`, `src-tauri/src/commands/audio.rs`, `src/features/tools/audio-shared/`, five `src/features/tools/audio-*/` folders, registry and `src/shared/fs/invoke.ts` additions.

**Verification (real results, 2026-12-11, machine with FFmpeg 9.0.1 + ffprobe on PATH):**

- `cargo test --lib` — **245 passed, 0 failed**, including 23 audio tests and real-FFmpeg end-to-end checks: WAV→FLAC conversion, trim, metadata write/read round-trip, and MP4→WAV extraction.
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo fmt --check` — clean.
- `npm test` — **200 passed, 0 failed** (audio shared helpers, five tool pages, and queue-store audio reconciliation).
- `npm run build` (tsc strict + Vite) — clean.
- The missing-FFmpeg path is covered by unit/UI tests (honest banner, disabled action, no batch invoke). Real interactive UI walkthrough is still pending user confirmation.

**Acceptance:** all five tools usable end-to-end when FFmpeg is present — **met on this machine with a real system FFmpeg**; missing engine → honest error and disabled action, core unaffected — **met and tested**; outputs local-only, staged, and saveable through the shared flow — **met**; licence review recorded in `NOTICE` — **met**.

**Risks:** encoder availability varies by FFmpeg build (mitigation: surface FFmpeg's own per-file error, never substitute silently); lossy re-encoding compounds quality loss on repeated compress/trim runs (stated in the UI); LGPL/GPL obligations if FFmpeg were ever bundled (mitigation: system-install only, nothing distributed); version drift may change tag/probe output (mitigation: tolerant JSON parsing and honest nulls).

---

### Milestone 11 — Video Tools

**Goal:** Video format conversion, compression, trimming, GIF, frame extraction, metadata.

**Engine:** FFmpeg, using the same model established in M10 — runtime-detected **system install** of `ffmpeg`/`ffprobe`, never bundled, downloaded, or linked. Discovery and ffprobe JSON probing are shared in `processing/ffmpeg.rs`; `processing/audio.rs` re-exports the shared engine so the M10 contract is unchanged.

**Tools:**

1. **Video Converter** — MP4/MKV/MOV (H.264 + AAC), WebM (VP9 + Opus), AVI (MPEG-4 + MP3), with quality and resolution caps.
2. **Video Compress** — always MP4 (H.264 + AAC), quality + optional resolution cap, `-compressed` suffix.
3. **Video Trim** — re-encodes a precise start/end range, preserving the source container family, `-trimmed` suffix.
4. **Video to GIF** — required range, 1–30 fps, optional width cap, real two-pass `palettegen`/`paletteuse`.
5. **Frame Extraction** — every N seconds (0.1–3600, max ~2,000 frames/file) or 1–100 strictly ascending timestamps; PNG/JPEG (quality 2–31), staged as `<stem>_frames`.
6. **Audio Extraction** — shared with M10 (`audio-extract`) and deliberately not duplicated.
7. **Video Metadata** — read-only container/codec/resolution/duration/stream/tag report from ffprobe.

**Implementation notes (2026-12-11):**

- `processing/ffmpeg.rs` — shared engine discovery (`OMNITOOLS_FFMPEG_PATH`, PATH scan, standard Windows/Linux install dirs, `-version` probe), `probe_json`, and `VIDEO_INPUT_EXTENSIONS`. No new dependencies.
- `processing/video.rs` — pure, unit-tested core: request validation, probe parsing, output planning/naming (case-insensitive batch stems, sanitized names), exact FFmpeg argument builders, sequential batch runner with cancellation checkpoints, frame-bundle extraction, metadata reports, and honest failure when an encoder is absent. Resolution caps use `min(ih, N)` so a smaller source is never upscaled.
- `commands/video.rs` — thin shells: `video_engine_info`, `video_batch_files`, `video_metadata`, `video_cancel`, and `video_save_frames`. File outputs reuse the shared `StagingManager` + `save_converted` / `save_all_converted` / `discard_staged` flow. Frame bundles are directories, so `video_save_frames` copies a staged bundle into a new `_1`/`_2`-uniquified subfolder of the chosen destination and removes partial copies on failure.
- Frontend `src/features/tools/video-shared/` — one `VideoBatchTool` workspace (engine banner, queue filtering, progress, staged saves, clear/discard, frame-folder save) plus shared `VideoEncodingFields`; six thin pages/manifests. `FileQueue` shows real frame counts, and the queue store reconciles video outcomes without fabricating dimensions when ffprobe reports none.
- Registry adds the six tools under `files`; `pickVideoDestination` and `pickDirectory` are the only new frontend wrappers. No new Tauri capabilities.

**Files:** `src-tauri/src/processing/ffmpeg.rs`, `src-tauri/src/processing/video.rs`, `src-tauri/src/commands/video.rs`, `src/features/tools/video-shared/`, six `src/features/tools/video-*/` folders, registry plus queue-store/`FileQueue`/`invoke.ts` additions.

**Verification (real results, 2026-12-11, machine with FFmpeg 9.0.1 + ffprobe on PATH):**

- `cargo test --lib` — **285 passed, 0 failed**, including 35 `processing::video` tests (real-FFmpeg MP4→MKV conversion, compression, trim, GIF, interval/timestamp frame extraction, metadata) and 5 frame-bundle save tests (unique naming, byte-for-byte copy, empty/nested cleanup, missing destination).
- `cargo clippy --all-targets -- -D warnings` — clean.
- `cargo fmt --check` — clean.
- `npm test` — **212 passed, 0 failed** (video queue reconciliation, converter, frame extraction, GIF, metadata).
- `npm run build` (tsc strict + Vite) — clean.
- The missing-FFmpeg path is covered by unit/UI tests (honest banner, disabled action, no batch invoke). Real interactive UI walkthrough is still pending user confirmation.

**Acceptance:** all six video tools usable end-to-end when FFmpeg is present — **met on this machine with a real system FFmpeg**; honest per-file errors for unsupported/corrupt inputs and missing encoders — **met and tested**, FFmpeg's own reason is surfaced; missing engine → honest banner, disabled action, core unaffected — **met and tested**; no video codecs bundled, engine is a runtime-detected system install — **met**; outputs local-only, staged, and saveable through the shared flow (frame bundles via `video_save_frames`) — **met**; licence review updated in `NOTICE` — **met**.

**Risks:** encoder availability varies by FFmpeg build (mitigation: surface FFmpeg's own per-file error, never substitute silently); lossy re-encoding compounds quality loss on repeated compress/trim runs (stated in the UI); GIF/file size can explode on long ranges (mitigation: fps/width bounds and a ~10,000-frame safety refusal); frame timestamps are subject to decoder/keyframe accuracy (stated honestly); LGPL/GPL obligations if FFmpeg were ever bundled (mitigation: system-install only, nothing distributed); version drift may change probe output (mitigation: tolerant JSON parsing and honest nulls).

---

### Milestone 12 — Developer and Data Converters (planned)

**Goal:** Pure-Rust/TypeScript data and text conversions — no heavy native dependencies.

**Tools (grouped):**

1. **Data Converter** — JSON/YAML/XML/CSV/TOML conversions, with validation and clear per-row error reporting.
2. **Text Converter** — Markdown↔HTML, Base64 encode/decode, URL encode/decode.
3. **Utilities** — UUID generation, JWT decode/inspection (no secret logging), regex tester, color conversion (hex/rgb/hsl), timestamp conversion (Unix ↔ ISO-8601).

**Technical notes:** JWT decode is inspection only — never log or display secrets beyond the user's own input. Formatters/validators return structured errors the UI renders inline.

**Files:** `processing/` pure modules (Rust serde-based where speed matters, TS where not), `src/features/tools/dev-*/`.

**Verification:** schema-invalid inputs rejected with reasons; round-trip conversions preserve data; Base64 URL-safe variants handled.

**Acceptance:** all conversions run off CPU locally, no network, zero `unwrap()` in UI-invoked paths.

---

### Milestone 13 — Archive Tools (planned)

**Goal:** Archive creation, extraction, and inspection.

**Tools (grouped):**

1. **Archive Manager** — ZIP creation/extraction; TAR/TAR.GZ extraction; 7Z extraction; archive inspection (list contents, sizes, dates).
2. Additional formats only after licence review.

**Technical notes:** ZIP via `zip` crate (MIT/Apache-2.0, pure Rust); TAR/TAR.GZ via `tar` + `flate2`/bzip2 crates (MIT/Apache-2.0). **7Z:** `sevenz-rust` or external 7-Zip binary — licence review first. **RAR:** unRAR's licence is **not OSI-approved** — do not integrate unRAR; RAR remains unsupported, communicated honestly in the UI. Extraction validates paths via `paths.rs` (no symlink escapes, no traversal out of the output folder).

**Files:** `commands/archive.rs`, `processing/archive.rs`, `src/features/tools/archive-*/`.

**Verification:** zip/tar round-trip with content hash verification; zip-slip-style traversal payloads rejected; 7Z listing (if engine cleared); RAR explicitly unsupported with a clear message.

**Acceptance:** extraction never writes outside the chosen folder; unsupported formats → clear error, never silent failure; `cargo-deny` green.

---

### Milestone 14 — File and Folder Utilities (planned)

**Goal:** Local file/folder analysis and bulk operations, all pure Rust/std.

**Tools:**

1. **Duplicate Finder** — hash-based grouping; compare-before-delete; user confirms each deletion.
2. **Folder Size Analyzer** — recursive size aggregation with tree view.
3. **File Size Analyzer** — largest-files listing.
4. **File Splitter and Joiner** — split into parts, rejoin with hash verification.
5. **Directory Tree Generator** — printable/copyable tree listing.
6. **File Metadata Inspector** — size, timestamps, permissions, owner where available.
7. **Bulk File Organizer** — rules-based moves (by extension/date/size) with preview and undo.

**Technical notes:** All operations local, scoped paths via `paths.rs`; destructive ops (delete, move, overwrite) require preview + explicit apply; undo journal where feasible (carry the M5 rename undo pattern).

**Files:** `commands/files.rs`, `processing/files.rs`, `src/features/tools/files-*/`.

**Verification:** duplicate detection on known fixture sets; splitter rejoin byte-identical; traversal/symlink escape rejection; undo restores exactly.

**Acceptance:** no data-loss path without preview; CI green both OSes (Windows long-path/UNC care included in path-validation tests).

---

### Milestone 15 — Text and Productivity (planned)

**Goal:** Local text utilities with no network dependencies.

**Tools:**

1. **Word/Character/Line Counter** — with selection awareness.
2. **Text Diff** — side-by-side or inline diff of two texts/files.
3. **Text Sorter** — sort lines, natural sort option, dedupe.
4. **Duplicate Line Remover** — with case-sensitivity toggle.
5. **Whitespace Cleaner** — trailing spaces, tabs, blank-line normalization, with preview.
6. **QR and Barcode Generator** — encode text/URL to QR (crates: licence check, e.g. `qr-code`).
7. **Markdown Editor** — local edit/preview, save via save dialog.

**Files:** `processing/text.rs`, `src/features/tools/text-*/`.

**Verification:** diff correctness on known pairs; counter matches `wc` on fixtures; QR output decodable (generate a fixture QR and read it back, or structural checks).

**Acceptance:** all tools work on files of several MB without blocking the UI (streaming/chunked where needed).

---

### Milestone 16 — Font and E-book Tools (planned)

**Goal:** Font and EPUB inspection/conversion.

**Tools:**

1. **Font Tools** — font conversion (TTF/OTF/WOFF where crates allow) and inspection (family name, style, glyph count, licensing metadata where embedded).
2. **EPUB Tools** — EPUB conversion and metadata (EPUB is ZIP-based HTML/CSS; largely parseable in pure Rust).

**Technical notes:** Crate selection (`ttf-parser`, `epub`-family) subject to licence review (MIT/Apache preferred). Font embedding licences are not validated by the app — UI shows only embedded metadata, never legal advice.

**Files:** `commands/fonts.rs`, `commands/ebook.rs`, `src/features/tools/font-*`, `src/features/tools/epub-*`.

**Verification:** metadata read from fixture fonts/EPUBs; conversion output opens in reference readers where feasible.

---

### Milestone 17 — OCR (planned)

**Goal:** OCR for scanned documents — **strictly opt-in, never in the core installer or MVP.**

**Engine candidate: Tesseract** (Apache-2.0) + traineddata language-model downloads. Models download on demand with explicit user consent; never pre-bundled.

**Tools:**

1. **Scanned PDF OCR** — OCR on image-only PDFs.
2. **Image to Text** — OCR on image files.
3. **Searchable PDF generation** — PDF with hidden text layer over the scanned images (requires PDF writing; pdfium candidate or `lopdf` output with text layer).
4. **Batch OCR** — queue-based OCR over many files with per-file progress and errors.
5. **Optional language packs** — user chooses which traineddata languages to download.

**Native vs scanned (critical distinction):**

- **Native-text PDFs** (text layer present) are handled in M7 (PDF to Text) without OCR.
- **Scanned/image-only PDFs** require OCR. The app detects the absence of a text layer and offers OCR **only with explicit consent**; it never OCRs silently.

**Files:** new command module (shell over tesseract binary or FFI — licence-reviewed), `src/features/tools/ocr-*/`.

**Verification:** OCR accuracy on fixture scanned documents; language-pack download flow; consent gate blocks OCR until accepted; searchable PDF output contains a text layer.

**Acceptance:** OCR unavailable until user opts in; core app fully functional without any OCR binaries or model downloads; `cargo-deny` green on all OCR crates.

**Risks:** model downloads are network activity — documented in PRIVACY.md, off by default, user-initiated only; OCR accuracy varies by language/scan quality — set expectations honestly.

---

### Milestone 18 — Advanced Processing Infrastructure (planned)

**Goal:** Harden the shared queue for long, large batches.

**Work:**

1. **Queue improvements** — priority ordering, per-tool concurrency limits, pause/resume.
2. **Cancellation** — mid-file stop with temp-file cleanup; cancel in flight never leaves partial outputs masquerading as complete.
3. **Memory management** — streaming transforms, bounded batch workers, no whole-file loading where avoidable.
4. **Temporary-file recovery** — detect and clean orphaned temp files on next launch; optional user prompt.
5. **Processing history** — local-only log of completed batches (what, when, input/output folders); no telemetry, never leaves the machine.
6. **Presets** — save/load option sets per tool.

**Files:** `src/shared/queue/store.ts` extensions, `processing/` batch modules, Rust history/preset persistence.

**Verification:** 1000+ file batch cancels cleanly; temp files cleaned after cancel; history survives restart; presets round-trip.

---

### Milestone 19 — Settings and Personalization (planned)

**Goal:** User-controlled defaults and appearance, all local.

**Work:**

1. **Output defaults** — default output-folder policy ("next to source" vs chosen folder).
2. **Conversion presets** — named per-tool option sets (from M18).
3. **Keyboard shortcuts** — customizable palette and tool shortcuts.
4. **Favorites and recents** — persisted locally (carry the M3 deferred work honestly).
5. **Theme customization** — accent colour, system-follow, dark/light.
6. **Privacy dashboard** — capabilities list, network-behaviour statement, optional update-check toggle (off by default).

**Files:** `src/features/settings/*`, Tauri store or local JSON for persistence.

**Verification:** preset save/load round-trip; shortcut conflict detection; privacy panel lists every capability accurately.

---

### Milestone 20 — Production Release (planned)

**Goal:** Ship the first release. Absorbs the release-preparation work previously slotted at the old M6 (licence audit, hardening, packaging, release workflow, documentation, polish) — none started.

**Work:**

1. **Windows installers and portable build** — NSIS + MSI + portable .exe zip.
2. **Linux packaging** — AppImage + deb + rpm, built on `ubuntu-24.04` CI (cannot cross-compile from Windows — Section 2.1).
3. **Licence and security audits** — `cargo-deny` + npm licence script gates, `NOTICE` finalized, capability audit, `paths.rs` adversarial tests (symlinks, `..`, UNC, long paths, permission-denied dirs).
4. **Performance and accessibility audits** — 200-file batch timing, memory on large batches, keyboard-only walkthrough, reduced motion, contrast check.
5. **Documentation** — README (privacy/offline statement first), CONTRIBUTING, `PRIVACY.md`, issue/PR templates, `ADDING_A_TOOL.md` updated with post-M5 lessons.
6. **GitHub release automation** — tag-triggered matrix builds, artifact staging, GitHub Release with SHA-256 checksums; first release prerelease-tagged.
7. **Checksums and release verification** — checksums published with artifacts; verification instructions in docs.

**Verification:** fresh Windows VM installs via NSIS cleanly (WebView2 auto-bootstrap); Linux AppImage on Ubuntu 24.04; fully offline use with zero network egress; all M1–M5 tools still pass their tests.

**Acceptance criteria (release gate):** CI green including the licence gate; all implemented tools work on Windows + Linux; zero network egress confirmed; documentation complete; `v0.1.0` prerelease published with artifacts + checksums.

**Risks:** Linux packaging intricacies (AppImage tooling, desktop file, icon sizes) — budget iteration time; installer signing deferred (document why + SmartScreen note for users); WebView2 bootstrap on old Windows 10 (document supported versions).

---

## 9. Testing strategy

| Layer | Tool | What it covers | Owner of truth |
|---|---|---|---|
| Pure Rust | built-in `cargo test` | hashing vectors, rename planner matrix, image round-trips, PDF ops, path validation, archive round-trips | `src-tauri/src/processing/*` |
| Command-level | `cargo test` (invoke fns directly, no IPC) | error mapping, batch semantics, cancellation, copy-first safety | `src-tauri/src/commands/*` |
| TS logic | vitest | registry invariants, fuzzy matcher, queue store with a mocked-invoke adapter | `src/registry`, `src/shared/queue` |
| UI | manual checklists + optional Playwright (M6+) | keyboard flows, themes, a11y, states, consent gates (OCR/feature packs) | `app/`, `shared/ui` |
| System | CI matrix (windows / ubuntu) | toolchain, licence gate, packaging artifacts | `.github/workflows` |
| Fixtures | generated-in-tests + tiny committed binaries | avoid repo bloat / licence issues | `tests/fixtures` |

**PDF-specific additions:**
- Corpus of fixture PDFs: encrypted, corrupt/malformed, scanned/image-only, native-text, XFA-ish where `lopdf` handles it honestly.
- Per-file error assertions: one bad file in a batch must not fail the other files.
- Native vs scanned routing test: text-layer detection before `PDF to Text`; OCR path only under explicit opt-in consent (M17).

**Engine-gated additions (M8–M11):** LibreOffice/FFmpeg version checks, deterministic output for fixed inputs, trim-boundary accuracy within codec limits; missing engine → honest error, no crash.

**Archive additions:** zip/tar round-trip with hash verification; zip-slip traversal payloads rejected; RAR explicitly unsupported with a clear message.

**Licence gate:** `cargo-deny` + npm licence script run in CI on every PR; `NOTICE` regenerated and reviewed per release.

**Never-test-only-one-OS rule:** any file- or webview-touching feature must be exercised on both OSes in CI or in a manual Linux pass before a milestone closes.

---

## 10. Major risks and mitigations

| Risk | Severity | Mitigation |
|---|---|---|
| `cargo` not on PATH in VS Code terminal (confirmed on this machine) | M1 blocker | set user PATH in M1 step 1; document in README dev setup |
| lopdf fails on malformed real-world PDFs | Medium | per-file honest errors, curated corpus, optional `pdfium` path later |
| `libwebp-sys` MSVC C-build friction | Medium | gate WebP-lossy behind a cargo feature; fallback = WebP-lossless-only |
| Linux packaging churn discovered late | Medium | Linux CI mandatory from M1–M2; distribution trial runs by M20, not after |
| Scope creep and feature envy from competitors | High | registry architecture + `ADDING_A_TOOL` contract makes additions cheap but serialized; MVP fence enforced in acceptance criteria |
| AGPL/GPL contamination via convenience deps | Medium | `cargo-deny` + npm licence script as CI gates from M3 onward |
| WebKitGTK rendering divergence | Low–Medium | design tokens kept simple (flex/grid/hairlines); optional Linux CI screenshots |
| Updater/signing complexity post-MVP | Low | explicitly deferred, documented as roadmap; prerelease honest about SmartScreen |
| AI-assisted drift (large unreviewed diffs) | Medium | small milestones with hard acceptance criteria; CI gates; docs as an artifact of implementation |
| LibreOffice version drift / headless quality (M8) | Medium | sample corpus; best-effort messaging; **no perfect PDF→DOCX reconstruction promise** |
| PDFium binary size +4–5 MB, per-platform vendoring (M6/M7) | Medium | evaluation gate before render features; optional/not shipped if size budget fails |
| Tesseract model downloads + consent (M17) | Medium | opt-in feature pack; downloads user-initiated only; documented in PRIVACY.md |
| FFmpeg LGPL/GPL + ~100 MB external binary (M10/M11) | Medium | system install only; never bundled or downloaded, core installer unaffected; `NOTICE` records the runtime-executable decision |
| RAR/unRAR exclusion (M13) | Low | unRAR licence not OSI-approved — do not integrate; unsupported status shown in UI |
| Scanned vs native PDF confusion | Medium | explicit UI labels ("text layer found" / "scanned — OCR required"); OCR never silent |
| PDF→DOCX reconstruction limits (M8) | Medium | document best-effort layout; manage expectations in UI and docs |

---

## 11. Release preparation (Milestone 20)

Release-preparation work previously slotted at the old M6 ("Testing, packaging & release preparation" — **not started**) is re-homed here and planned, not done.

- **Licensing:** Apache-2.0 for all original code (`LICENSE` at root), subject to dependency compatibility audits above; `NOTICE` maintained.
- **Dependency licence auditing:** `cargo-deny` + npm licence script as CI gates (Section 6).
- **Docs:** README (privacy/offline statement up top), CONTRIBUTING, `PRIVACY.md`, `docs/ADDING_A_TOOL.md`, ADRs in `docs/decisions/`.
- **GitHub:** issue templates (bug report, tool request), PR template, CI on PRs, tag-triggered release workflow.
- **Windows installation packages:** NSIS + MSI + portable zip.
- **Linux packaging:** AppImage + deb + rpm, built on CI.
- **Automated checks:** fmt, clippy (`-D warnings`), `cargo test`, `tsc`, vitest, licence gate.
- **Transparent documentation of offline behaviour:** zero network requests in core; optional updater off by default; every capability listed in the in-app Privacy panel.

---

## 12. Definition of done — Milestone 1 (precise)

1. `cargo --version` succeeds from a **fresh** VS Code/OpenCode terminal (PATH fixed, user-level).
2. `C:\Users\Aditya\Desktop\OmniTools` is a git repo with an initial commit and no uncommitted changes.
3. Project scaffolded per the Section 3 folder skeleton (Tauri 2 + React + TS-strict + Vite + npm), with `npm run tauri dev` launching a window that reflects a saved-file change via HMR within 2 seconds.
4. `npm run tauri build` produces a Windows installer (NSIS or MSI) that installs and launches the stock app on this machine.
5. `npm run build` (TS strict, noUnusedLocals), `cargo clippy -- -D warnings`, and `cargo test` all pass locally.
6. `.github/workflows/ci.yml` runs the same checks on `windows-latest` **and** `ubuntu-24.04`, both green (Linux job includes webkit2gtk system deps).
7. `tauri.conf.json` has productName "OmniTools", version `0.1.0`, identifier `io.github.<user>.omnitools`.
8. `LICENSE` (Apache-2.0) + initial `NOTICE` committed; `docs/decisions/0001-stack.md` records the exact scaffolded versions chosen that day.
9. `tsconfig.json` has `"strict": true` and `noUncheckedIndexedAccess`.

---

## 13. Recommended first implementation task

**Milestone 1, exactly as scoped above — nothing else.** Concretely: fix the `cargo` PATH gap, `git init`, run `npm create tauri-app@latest` to scaffold the Tauri 2 + React-TS template into this directory, verify `tauri dev` hot-reload and the `tauri build` installer end-to-end, wire the two-OS CI workflow, and commit the `0001-stack.md` decision record with the actual pulled versions.

This is deliberately unglamorous: it de-risks every toolchain assumption in this plan within a single session, and produces the only artifact that can't be planned around — a running, building, CI-tested skeleton.

**Next milestone after M5:** M6 PDF Essentials was explicitly approved and implemented on 2026-11-06 (see Progress Tracker row 6 and Section 8). PDF↔Images remains gated: no render-based work starts until the pdfium evaluation (Section 6.4) documents licence/size go/no-go. Beyond that gate, no M7–M20 work may begin without explicit approval.
