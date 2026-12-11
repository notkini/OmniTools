import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AudioExtractPage, {
  __resetAudioExtractStoreForTests,
} from "./AudioExtract";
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
  pickVideoFiles,
  pickDirectory,
  pickAudioDestination,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickVideoFiles = vi.mocked(pickVideoFiles);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickAudioDestination = vi.mocked(pickAudioDestination);

const ENGINE_AVAILABLE = {
  available: true,
  ffmpegPath: "C:\\ffmpeg\\bin\\ffmpeg.exe",
  ffprobePath: "C:\\ffmpeg\\bin\\ffprobe.exe",
  version: "ffmpeg version 9.0.1-essentials_build",
};

const completedOutcome = {
  kind: "completed",
  path: "C:\\video\\clip.mp4",
  outputPath: "C:\\staging\\clip.mp3",
  stagedFileId: "staged-audio-4",
  inputSizeBytes: 8192,
  outputSizeBytes: 2048,
  format: "MP3",
  durationSeconds: 12,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickVideoFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickAudioDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "audio_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "audio_batch_files") return Promise.resolve([completedOutcome]);
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetAudioExtractStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <AudioExtractPage />
    </ToastProvider>,
  );

async function addVideos(paths: string[]) {
  mockPickVideoFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add videos/i }));
  await waitFor(() => {
    expect(screen.getByText("clip.mp4")).toBeDefined();
  });
}

describe("Audio Extraction", () => {
  it("uses the video picker and invokes the extract request", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addVideos(["C:\\video\\clip.mp4"]);

    fireEvent.click(screen.getByRole("button", { name: "Extract audio 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mp4"],
        request: { op: "extract", format: "mp3", bitrateKbps: 192 },
      });
    });
    expect(mockPickVideoFiles).toHaveBeenCalled();
  });

  it("extracts to a lossless container without sending a bitrate", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addVideos(["C:\\video\\clip.mp4"]);

    fireEvent.change(screen.getByLabelText("Output format"), {
      target: { value: "flac" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Extract audio 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mp4"],
        request: { op: "extract", format: "flac" },
      });
    });
  });

  it("refuses audio files and points at the converter", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);

    mockPickVideoFiles.mockResolvedValue(["C:\\audio\\song.mp3"]);
    fireEvent.click(screen.getByRole("button", { name: /add videos/i }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not a video/i);
    expect(alert.textContent).toMatch(/song\.mp3/);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });

  it("shows the extracted duration from real output metadata", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addVideos(["C:\\video\\clip.mp4"]);

    fireEvent.click(screen.getByRole("button", { name: "Extract audio 1 file" }));

    await waitFor(() => {
      expect(screen.getByText(/MP3 · 0:12/)).toBeDefined();
    });
  });
});
