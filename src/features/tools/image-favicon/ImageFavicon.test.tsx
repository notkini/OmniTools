import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageFaviconPage, {
  __resetImageFaviconStoreForTests,
} from "./ImageFavicon";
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
  path: "C:\\images\\logo.png",
  outputPath: "C:\\staging\\batch-0\\logo-favicon.ico",
  stagedFileId: "staged-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 4096,
  format: "ico",
  width: 256,
  height: 256,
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
  __resetImageFaviconStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageFaviconPage />
    </ToastProvider>,
  );

describe("Favicon Generator", () => {
  it("sends the favicon op for a queued source image", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\images\\logo.png"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add a source image/i }));
    await waitFor(() => expect(screen.getByText("logo.png")).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /generate favicon 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          paths: ["C:\\images\\logo.png"],
          request: { op: "favicon" },
        }),
      );
    });
  });

  it("rejects a non-image at add time", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\docs\\notes.pdf"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add a source image/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/cannot be turned into a favicon/i);
    expect(screen.queryByText("notes.pdf")).toBeNull();
  });
});
