import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageCompressPage, {
  __resetImageCompressStoreForTests,
} from "./ImageCompress";
import { ToastProvider } from "../../../components/feedback/Toast";

vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickImageFiles: vi.fn(),
  pickBase64Files: vi.fn(),
  pickDirectory: vi.fn(),
  pickImageDestination: vi.fn(),
  pickImageStamp: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickImageFiles,
  pickDirectory,
  pickImageDestination,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickImageFiles = vi.mocked(pickImageFiles);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickImageDestination = vi.mocked(pickImageDestination);

const completedOutcome = {
  kind: "completed",
  path: "C:\\images\\photo.png",
  outputPath: "C:\\staging\\batch-0\\photo-compressed.png",
  stagedFileId: "staged-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 1024,
  format: "png",
  width: 100,
  height: 80,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickImageFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickImageDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "imageex_batch_files") return Promise.resolve([completedOutcome]);
    if (command === "image_thumbnail") {
      return Promise.resolve("data:image/png;base64,AAAA");
    }
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  vi.clearAllMocks();
  __resetImageCompressStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageCompressPage />
    </ToastProvider>,
  );

async function addPhoto() {
  mockPickImageFiles.mockResolvedValue(["C:\\images\\photo.png"]);
  renderPage();
  fireEvent.click(screen.getByRole("button", { name: /add images/i }));
  await waitFor(() => expect(screen.getByText("photo.png")).toBeDefined());
}

describe("Image Compress", () => {
  it("sends the default quality and compress op to the batch command", async () => {
    await addPhoto();
    fireEvent.click(screen.getByRole("button", { name: /compress 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          jobId: expect.any(String),
          paths: ["C:\\images\\photo.png"],
          request: { op: "compress", quality: 80 },
        }),
      );
    });
  });

  it("sends the adjusted JPEG quality", async () => {
    await addPhoto();
    fireEvent.change(screen.getByRole("slider"), { target: { value: "40" } });
    fireEvent.click(screen.getByRole("button", { name: /compress 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({ request: { op: "compress", quality: 40 } }),
      );
    });
  });

  it("rejects non-compressible inputs at add time", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\downloads\\scan.tiff"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add images/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/only png, jpeg and webp/i);
    expect(screen.queryByText("scan.tiff")).toBeNull();
  });
});
