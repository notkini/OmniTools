import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import AudioConvertPage, {
  __resetAudioConvertStoreForTests,
} from "./AudioConvert";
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
  path: "C:\\audio\\song.wav",
  outputPath: "C:\\staging\\song.mp3",
  stagedFileId: "staged-audio-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 1024,
  format: "MP3",
  durationSeconds: 65.4,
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
  __resetAudioConvertStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <AudioConvertPage />
    </ToastProvider>,
  );

async function addFiles(paths: string[]) {
  mockPickAudioFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add audio files/i }));
  await waitFor(() => {
    expect(screen.getByText("song.wav")).toBeDefined();
  });
}

describe("Audio Converter", () => {
  it("shows an honest banner and blocks conversion when FFmpeg is missing", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "audio_engine_info") {
        return Promise.resolve({
          available: false,
          message:
            "FFmpeg was not found. Install FFmpeg and reopen this tool, or set OMNITOOLS_FFMPEG_PATH.",
        });
      }
      return Promise.resolve();
    });
    renderPage();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/FFmpeg was not found/i);
    expect(alert.textContent).toMatch(/OMNITOOLS_FFMPEG_PATH/);

    await addFiles(["C:\\audio\\song.wav"]);
    const action = screen.getByRole("button", { name: "Convert 1 file" });
    expect((action as HTMLButtonElement).disabled).toBe(true);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });

  it("invokes audio_batch_files with the convert request", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.wav"],
        request: { op: "convert", format: "mp3", bitrateKbps: 192 },
      });
    });
  });

  it("hides the bitrate for lossless output and omits it from the request", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.change(screen.getByLabelText("Output format"), {
      target: { value: "wav" },
    });
    expect(screen.queryByLabelText("Bitrate")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("audio_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\audio\\song.wav"],
        request: { op: "convert", format: "wav" },
      });
    });
  });

  it("refuses non-audio files with an explicit message", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);

    mockPickAudioFiles.mockResolvedValue(["C:\\docs\\report.txt"]);
    fireEvent.click(screen.getByRole("button", { name: /add audio files/i }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not audio/i);
    expect(alert.textContent).toMatch(/report\.txt/);
    expect(mockInvoke).not.toHaveBeenCalledWith("audio_batch_files", expect.anything());
  });

  it("shows the real duration and saves with the audio save dialog", async () => {
    mockPickAudioDestination.mockResolvedValue("C:\\out\\song.mp3");
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\audio\\song.wav"]);

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));

    await waitFor(() => {
      expect(screen.getByText(/MP3 · 1:05/)).toBeDefined();
    });

    const saveButton = await screen.findByRole("button", { name: /save song\.wav/i });
    fireEvent.click(saveButton);
    await waitFor(() => {
      expect(mockPickAudioDestination).toHaveBeenCalledWith("song.mp3");
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-audio-0",
        destination: "C:\\out\\song.mp3",
      });
    });
  });
});
