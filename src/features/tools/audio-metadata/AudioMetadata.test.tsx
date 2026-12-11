import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AudioMetadataPage, {
  __resetAudioMetadataStoreForTests,
} from "./AudioMetadata";
import { ToastProvider } from "../../../components/feedback/Toast";

vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickAudioFiles: vi.fn(),
  pickVideoFiles: vi.fn(),
  pickDirectory: vi.fn(),
  pickAudioDestination: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickAudioFiles,
  pickDirectory,
  pickAudioDestination,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickAudioFiles = vi.mocked(pickAudioFiles);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickAudioDestination = vi.mocked(pickAudioDestination);

const ENGINE_AVAILABLE = {
  available: true,
  ffmpegPath: "C:\\ffmpeg\\bin\\ffmpeg.exe",
  ffprobePath: "C:\\ffmpeg\\bin\\ffprobe.exe",
  version: "ffmpeg version 9.0.1-essentials_build",
};

const metadataReport = {
  path: "C:\\audio\\song.mp3",
  fileName: "song.mp3",
  fileSizeBytes: 4096,
  format: "MP3",
  durationSeconds: 125,
  bitrateKbps: 192,
  sampleRateHz: 44100,
  channels: 2,
  codec: "mp3",
  tags: {
    title: "Existing Title",
    artist: "Existing Artist",
    album: null,
    albumArtist: null,
    year: "2026",
    track: null,
    genre: "Ambient",
    comment: null,
  },
  entries: [
    { key: "title", value: "Existing Title" },
    { key: "artist", value: "Existing Artist" },
  ],
  writable: true,
  note: null,
  error: null,
};

const completedOutcome = {
  kind: "completed",
  path: "C:\\audio\\song.mp3",
  outputPath: "C:\\staging\\song.mp3",
  stagedFileId: "staged-audio-3",
  inputSizeBytes: 4096,
  outputSizeBytes: 4096,
  format: "MP3",
  durationSeconds: 125,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickAudioFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickAudioDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "audio_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "audio_metadata") return Promise.resolve([metadataReport]);
    if (command === "audio_batch_files") return Promise.resolve([completedOutcome]);
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetAudioMetadataStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <AudioMetadataPage />
    </ToastProvider>,
  );

async function addFiles(paths: string[]) {
  mockPickAudioFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add audio to inspect/i }));
  await waitFor(() => {
    expect(mockInvoke).toHaveBeenCalledWith("audio_metadata", { paths });
  });
}

describe("Audio Metadata", () => {
  it("reads tags with ffprobe and prefills the editor from the first file", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.mp3"]);

    const title = screen.getByLabelText("Title") as HTMLInputElement;
    const artist = screen.getByLabelText("Artist") as HTMLInputElement;
    await waitFor(() => {
      expect(title.value).toBe("Existing Title");
      expect(artist.value).toBe("Existing Artist");
    });
    expect(screen.getByText("MP3 · 2:05 · 192 kbps · 4.0 KB")).toBeDefined();
    expect(screen.getByText("Existing Title")).toBeDefined();
  });

  it("writes the edited tags to every queued file", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.mp3"]);

    await waitFor(() => {
      expect((screen.getByLabelText("Title") as HTMLInputElement).value).toBe(
        "Existing Title",
      );
    });
    fireEvent.change(screen.getByLabelText("Title"), {
      target: { value: "New Title" },
    });
    fireEvent.change(screen.getByLabelText("Artist"), {
      target: { value: "" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Write tags 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.mp3"],
        request: {
          op: "metadata",
          tags: {
            title: "New Title",
            artist: "",
            album: "",
            albumArtist: "",
            year: "2026",
            track: "",
            genre: "Ambient",
            comment: "",
          },
        },
      });
    });
  });

  it("blocks tag writing when no queued container can store tags", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "audio_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
      if (command === "audio_metadata") {
        return Promise.resolve([
          {
            ...metadataReport,
            path: "C:\\audio\\song.aac",
            fileName: "song.aac",
            format: "AAC",
            tags: {},
            entries: [],
            writable: false,
            note:
              "AAC (ADTS) files cannot store tags reliably. Convert the file to M4A first.",
          },
        ]);
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.aac"]);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/None of the queued files can store tags/i);
    expect(screen.getAllByText(/cannot store tags reliably/i).length).toBeGreaterThan(0);

    const action = screen.getByRole("button", { name: "Write tags 1 file" });
    expect((action as HTMLButtonElement).disabled).toBe(true);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });

  it("reports a per-file read failure without hiding the other rows", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "audio_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
      if (command === "audio_metadata") {
        return Promise.resolve([
          {
            ...metadataReport,
            path: "C:\\audio\\broken.mp3",
            fileName: "broken.mp3",
            tags: {},
            entries: [],
            writable: false,
            error: {
              code: "invalid_input",
              message: "broken.mp3: invalid data found when processing input",
            },
          },
        ]);
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\broken.mp3"]);

    expect(
      await screen.findByText(/invalid data found when processing input/i),
    ).toBeDefined();
  });
});
