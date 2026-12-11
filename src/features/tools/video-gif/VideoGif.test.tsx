import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import VideoGifPage, { __resetVideoGifStoreForTests } from "./VideoGif";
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

const completedGif = {
  kind: "completed",
  path: "C:\\video\\clip.mp4",
  outputPath: "C:\\staging\\clip-gif.gif",
  stagedFileId: "staged-video-0",
  inputSizeBytes: 1000,
  outputSizeBytes: 500,
  format: "GIF",
  width: 320,
  height: 180,
  durationSeconds: 3,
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
    if (command === "video_batch_files") return Promise.resolve([completedGif]);
    if (command === "video_metadata") {
      return Promise.resolve([
        { path: "C:\\video\\clip.mp4", durationSeconds: 10 },
      ]);
    }
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetVideoGifStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <VideoGifPage />
    </ToastProvider>,
  );

async function addClip() {
  mockPickVideoFiles.mockResolvedValue(["C:\\video\\clip.mp4"]);
  fireEvent.click(
    screen.getByRole("button", { name: /add videos to turn into gifs/i }),
  );
  await waitFor(() => {
    expect(screen.getByText("clip.mp4")).toBeDefined();
  });
}

describe("Video to GIF", () => {
  it("builds a real GIF request from the range, fps and width cap", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    fireEvent.change(screen.getByLabelText("Start"), {
      target: { value: "0.5" },
    });
    fireEvent.change(screen.getByLabelText("End"), {
      target: { value: "3.5" },
    });
    fireEvent.change(screen.getByLabelText("Frame rate"), {
      target: { value: "10" },
    });
    fireEvent.change(screen.getByLabelText("Width cap (optional)"), {
      target: { value: "320" },
    });

    fireEvent.click(screen.getByRole("button", { name: "Make GIF 1 file" }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("video_batch_files", {
        jobId: expect.any(String),
        paths: ["C:\\video\\clip.mp4"],
        request: {
          op: "gif",
          startSeconds: 0.5,
          endSeconds: 3.5,
          gifFps: 10,
          gifWidth: 320,
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByText(/GIF · 320 × 180 · 0:03/)).toBeDefined();
    });
  });

  it("refuses an out-of-range frame rate without invoking the engine", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    fireEvent.change(screen.getByLabelText("End"), {
      target: { value: "3" },
    });
    fireEvent.change(screen.getByLabelText("Frame rate"), {
      target: { value: "31" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Make GIF 1 file" }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/between 1 and 30 fps/i);
    expect(mockInvoke).not.toHaveBeenCalledWith("video_batch_files", expect.anything());
  });
});
