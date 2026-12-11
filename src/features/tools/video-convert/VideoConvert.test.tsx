import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import VideoConvertPage, {
  __resetVideoConvertStoreForTests,
} from "./VideoConvert";
import { ToastProvider } from "../../../components/feedback/Toast";

vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickVideoFiles: vi.fn(),
  pickVideoDestination: vi.fn(),
  pickDirectory: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickVideoFiles,
  pickVideoDestination,
  pickDirectory,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickVideoFiles = vi.mocked(pickVideoFiles);
const mockPickVideoDestination = vi.mocked(pickVideoDestination);
const mockPickDirectory = vi.mocked(pickDirectory);

const ENGINE_AVAILABLE = {
  available: true,
  ffmpegPath: "C:\\ffmpeg\\bin\\ffmpeg.exe",
  ffprobePath: "C:\\ffmpeg\\bin\\ffprobe.exe",
  version: "ffmpeg version 9.0.1-essentials_build",
};

const completedOutcome = {
  kind: "completed",
  path: "C:\\video\\clip.mov",
  outputPath: "C:\\staging\\clip.webm",
  stagedFileId: "staged-video-0",
  inputSizeBytes: 4096,
  outputSizeBytes: 2048,
  format: "WEBM",
  width: 1920,
  height: 1080,
  durationSeconds: 65.4,
  frameCount: null,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickVideoFiles.mockResolvedValue(null);
  mockPickVideoDestination.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "video_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "video_batch_files") return Promise.resolve([completedOutcome]);
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetVideoConvertStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <VideoConvertPage />
    </ToastProvider>,
  );

async function addFiles(paths: string[]) {
  mockPickVideoFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add videos to convert/i }));
  await waitFor(() => {
    expect(screen.getByText(paths[0]!.split("\\").pop()!)).toBeDefined();
  });
}

describe("Video Converter", () => {
  it("shows an honest banner and blocks conversion when FFmpeg is missing", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "video_engine_info") {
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

    await addFiles(["C:\\video\\clip.mov"]);
    const action = screen.getByRole("button", { name: "Convert 1 file" });
    expect((action as HTMLButtonElement).disabled).toBe(true);
    expect(mockInvoke).not.toHaveBeenCalledWith("video_batch_files", expect.anything());
  });

  it("invokes video_batch_files with the chosen container, quality and cap", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\video\\clip.mov"]);

    fireEvent.change(screen.getByLabelText("Output format"), {
      target: { value: "webm" },
    });
    fireEvent.change(screen.getByLabelText("Quality"), {
      target: { value: "small" },
    });
    fireEvent.change(screen.getByLabelText("Resolution"), {
      target: { value: "p720" },
    });
    fireEvent.change(screen.getByLabelText("Audio bitrate"), {
      target: { value: "96" },
    });

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("video_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mov"],
        request: {
          op: "convert",
          format: "webm",
          quality: "small",
          resolution: "p720",
          audioBitrateKbps: 96,
        },
      });
    });
  });

  it("shows real dimensions and duration, then saves with the video dialog", async () => {
    mockPickVideoDestination.mockResolvedValue("C:\\out\\clip.webm");
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addFiles(["C:\\video\\clip.mov"]);

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));

    await waitFor(() => {
      expect(screen.getByText(/WEBM · 1920 × 1080 · 1:05/)).toBeDefined();
    });

    const saveButton = await screen.findByRole("button", { name: /save clip\.mov/i });
    fireEvent.click(saveButton);
    await waitFor(() => {
      expect(mockPickVideoDestination).toHaveBeenCalledWith("clip.webm");
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-video-0",
        destination: "C:\\out\\clip.webm",
      });
    });
  });

  it("refuses non-video files with an explicit message", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);

    mockPickVideoFiles.mockResolvedValue(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /add videos to convert/i }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not a video/i);
    expect(alert.textContent).toMatch(/report\.pdf/);
    expect(mockInvoke).not.toHaveBeenCalledWith("video_batch_files", expect.anything());
  });
});
