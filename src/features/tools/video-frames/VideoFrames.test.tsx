import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import VideoFramesPage, {
  __resetVideoFramesStoreForTests,
} from "./VideoFrames";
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

const completedFrames = {
  kind: "completed",
  path: "C:\\video\\clip.mp4",
  outputPath: "C:\\staging\\clip_frames",
  stagedFileId: "staged-video-0",
  inputSizeBytes: 1000,
  outputSizeBytes: 3000,
  format: "PNG frames",
  width: null,
  height: null,
  durationSeconds: 2,
  frameCount: 3,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickVideoFiles.mockResolvedValue(null);
  mockPickVideoDestination.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "video_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "video_batch_files") return Promise.resolve([completedFrames]);
    if (command === "video_save_frames") return Promise.resolve("C:\\out\\clip_frames");
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetVideoFramesStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <VideoFramesPage />
    </ToastProvider>,
  );

async function addClip() {
  mockPickVideoFiles.mockResolvedValue(["C:\\video\\clip.mp4"]);
  fireEvent.click(
    screen.getByRole("button", { name: /add videos to extract frames from/i }),
  );
  await waitFor(() => {
    expect(screen.getByText("clip.mp4")).toBeDefined();
  });
}

describe("Frame Extraction", () => {
  it("extracts interval frames and saves the staged folder via video_save_frames", async () => {
    mockPickDirectory.mockResolvedValue("C:\\out");
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    fireEvent.click(screen.getByRole("button", { name: "Extract frames 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("video_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mp4"],
        request: {
          op: "frames",
          frameFormat: "png",
          frameMode: "interval",
          frameIntervalSeconds: 1,
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByText(/PNG frames · 0:02 · 3 frames/)).toBeDefined();
    });

    const saveButton = await screen.findByRole("button", { name: /save clip\.mp4/i });
    fireEvent.click(saveButton);

    await waitFor(() => {
      expect(mockPickDirectory).toHaveBeenCalled();
      expect(mockInvoke).toHaveBeenCalledWith("video_save_frames", {
        stagedFileId: "staged-video-0",
        destination: "C:\\out",
      });
    });
    await waitFor(() => {
      expect(screen.getByText(/Done · Saved/)).toBeDefined();
    });
  });

  it("sends timestamp frames with the chosen JPEG quality", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    fireEvent.change(screen.getByLabelText("Extraction mode"), {
      target: { value: "timestamps" },
    });
    fireEvent.change(screen.getByLabelText("Timestamps (seconds)"), {
      target: { value: "0.5, 2, 6.25" },
    });
    fireEvent.change(screen.getByLabelText("Image format"), {
      target: { value: "jpeg" },
    });
    fireEvent.change(screen.getByLabelText("JPEG quality"), {
      target: { value: "6" },
    });

    fireEvent.click(screen.getByRole("button", { name: "Extract frames 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("video_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mp4"],
        request: {
          op: "frames",
          frameFormat: "jpeg",
          frameQuality: 6,
          frameMode: "timestamps",
          frameTimestamps: [0.5, 2, 6.25],
        },
      });
    });
  });

  it("refuses descending timestamps without invoking the engine", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    fireEvent.change(screen.getByLabelText("Extraction mode"), {
      target: { value: "timestamps" },
    });
    fireEvent.change(screen.getByLabelText("Timestamps (seconds)"), {
      target: { value: "2, 1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Extract frames 1 file" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/strictly ascending/i);
    expect(mockInvoke).not.toHaveBeenCalledWith("video_batch_files", expect.anything());
  });
});
