import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AudioTrimPage, { __resetAudioTrimStoreForTests } from "./AudioTrim";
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

const durationReport = {
  path: "C:\\audio\\song.wav",
  durationSeconds: 65.4,
};

const completedOutcome = {
  kind: "completed",
  path: "C:\\audio\\song.wav",
  outputPath: "C:\\staging\\song-trimmed.wav",
  stagedFileId: "staged-audio-2",
  inputSizeBytes: 2048,
  outputSizeBytes: 800,
  format: "WAV",
  durationSeconds: 30,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickAudioFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickAudioDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "audio_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "audio_metadata") return Promise.resolve([durationReport]);
    if (command === "audio_batch_files") return Promise.resolve([completedOutcome]);
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetAudioTrimStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <AudioTrimPage />
    </ToastProvider>,
  );

async function addFiles(paths: string[]) {
  mockPickAudioFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add audio to trim/i }));
  await waitFor(() => {
    expect(screen.getByText("song.wav")).toBeDefined();
  });
}

describe("Audio Trim", () => {
  it("reads real durations and shows them on the queue row", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_metadata", {
        paths: ["C:\\audio\\song.wav"],
      });
    });
    await waitFor(() => {
      expect(screen.getByText(/WAV · 1:05/)).toBeDefined();
      expect(screen.getByText(/1 file read locally · 1:05 total/)).toBeDefined();
    });
  });

  it("invokes trimming with the entered start and end", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.change(screen.getByLabelText("End"), { target: { value: "30" } });
    fireEvent.click(screen.getByRole("button", { name: "Trim 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.wav"],
        request: { op: "trim", startSeconds: 0, endSeconds: 30 },
      });
    });
  });

  it("refuses an end that is not greater than the start", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.change(screen.getByLabelText("End"), { target: { value: "0" } });
    fireEvent.click(screen.getByRole("button", { name: "Trim 1 file" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/greater than the start/i);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });

  it("refuses a blank end instead of inventing one", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.click(screen.getByRole("button", { name: "Trim 1 file" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/Enter a trim end in seconds/i);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });
});
