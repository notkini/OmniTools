import { describe, it, expect, vi, beforeEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import VideoMetadataPage from "./VideoMetadata";
import { ToastProvider } from "../../../components/feedback/Toast";

vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  pickVideoFiles: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  pickVideoFiles,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockPickVideoFiles = vi.mocked(pickVideoFiles);

const ENGINE_AVAILABLE = {
  available: true,
  ffmpegPath: "C:\\ffmpeg\\bin\\ffmpeg.exe",
  ffprobePath: "C:\\ffmpeg\\bin\\ffprobe.exe",
  version: "ffmpeg version 9.0.1-essentials_build",
};

const report = {
  path: "C:\\video\\clip.mp4",
  fileName: "clip.mp4",
  fileSizeBytes: 1048576,
  container: "MP4",
  durationSeconds: 65.4,
  bitrateKbps: 2500,
  width: 1920,
  height: 1080,
  videoCodec: "h264",
  frameRate: 29.97,
  audioCodec: "aac",
  sampleRateHz: 48000,
  channels: 2,
  streamCount: 2,
  streams: [
    {
      index: 0,
      kind: "video",
      codec: "h264",
      width: 1920,
      height: 1080,
      frameRate: 29.97,
      sampleRateHz: null,
      channels: null,
      bitrateKbps: 2400,
      language: null,
    },
    {
      index: 1,
      kind: "audio",
      codec: "aac",
      width: null,
      height: null,
      frameRate: null,
      sampleRateHz: 48000,
      channels: 2,
      bitrateKbps: 128,
      language: "eng",
    },
  ],
  entries: [{ key: "title", value: "Sample clip" }],
  error: null,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockPickVideoFiles.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "video_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "video_metadata") return Promise.resolve([report]);
    return Promise.resolve();
  });
});

const renderPage = () =>
  render(
    <ToastProvider>
      <VideoMetadataPage />
    </ToastProvider>,
  );

async function addClip() {
  mockPickVideoFiles.mockResolvedValue(["C:\\video\\clip.mp4"]);
  fireEvent.click(screen.getByRole("button", { name: /add videos to inspect/i }));
  await waitFor(() => {
    expect(mockInvoke).toHaveBeenCalledWith("video_metadata", {
      paths: ["C:\\video\\clip.mp4"],
    });
  });
}

describe("Video Metadata", () => {
  it("renders real codecs, dimensions, streams and tags read-only", async () => {
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);
    await addClip();

    await waitFor(() => {
      expect(screen.getByText(/MP4 · 1920 × 1080 · 1:05/)).toBeDefined();
    });
    expect(screen.getAllByText("h264").length).toBeGreaterThan(0);
    expect(screen.getAllByText("aac").length).toBeGreaterThan(0);
    expect(screen.getAllByText("29.97 fps").length).toBeGreaterThan(0);
    expect(screen.getByText("2500 kbps")).toBeDefined();
    expect(screen.getByText("Sample clip")).toBeDefined();
    expect(screen.getByText("#0 video")).toBeDefined();
    expect(screen.getByText("#1 audio")).toBeDefined();
    expect(screen.queryByRole("button", { name: /save/i })).toBeNull();
  });

  it("shows a per-file error for unreadable media", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "video_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
      if (command === "video_metadata") {
        return Promise.resolve([
          {
            ...report,
            path: "C:\\video\\broken.mp4",
            fileName: "broken.mp4",
            container: "MP4",
            width: null,
            height: null,
            durationSeconds: null,
            error: {
              code: "invalid_input",
              message: "could not read C:\\video\\broken.mp4: invalid data found",
            },
          },
        ]);
      }
      return Promise.resolve();
    });
    renderPage();
    await screen.findByText(/ffmpeg version 9\.0\.1/);

    mockPickVideoFiles.mockResolvedValue(["C:\\video\\broken.mp4"]);
    fireEvent.click(screen.getByRole("button", { name: /add videos to inspect/i }));

    const alerts = await screen.findAllByRole("alert");
    expect(
      alerts.some((alert) =>
        /invalid data found/.test(alert.textContent ?? ""),
      ),
    ).toBe(true);
  });
});
