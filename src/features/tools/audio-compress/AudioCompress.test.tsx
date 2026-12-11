import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AudioCompressPage, {
  __resetAudioCompressStoreForTests,
} from "./AudioCompress";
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

const completedOutcome = {
  kind: "completed",
  path: "C:\\audio\\song.flac",
  outputPath: "C:\\staging\\song.mp3",
  stagedFileId: "staged-audio-1",
  inputSizeBytes: 4096,
  outputSizeBytes: 1024,
  format: "MP3",
  durationSeconds: 90,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickAudioFiles.mockResolvedValue(null);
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
  __resetAudioCompressStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <AudioCompressPage />
    </ToastProvider>,
  );

async function addFiles(paths: string[]) {
  mockPickAudioFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add audio to compress/i }));
  await waitFor(() => {
    expect(screen.getByText("song.flac")).toBeDefined();
  });
}

describe("Audio Compress", () => {
  it("invokes compression with the default 128 kbps and no forced resample", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.flac"]);

    fireEvent.click(screen.getByRole("button", { name: "Compress 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.flac"],
        request: { op: "compress", bitrateKbps: 128 },
      });
    });
  });

  it("sends the chosen bitrate and sample rate", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.flac"]);

    fireEvent.change(screen.getByLabelText("Target bitrate"), {
      target: { value: "96" },
    });
    fireEvent.change(screen.getByLabelText("Sample rate"), {
      target: { value: "44100" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Compress 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.flac"],
        request: { op: "compress", bitrateKbps: 96, sampleRateHz: 44100 },
      });
    });
  });

  it("states the real output-container rule instead of guessing", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    expect(screen.getByText(/WAV, FLAC, WMA and other sources become MP3/i)).toBeDefined();
  });
});
