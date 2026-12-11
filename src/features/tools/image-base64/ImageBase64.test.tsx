import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageBase64Page, {
  __resetImageBase64StoreForTests,
} from "./ImageBase64";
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
  pickBase64Files,
  pickDirectory,
  pickImageDestination,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickImageFiles = vi.mocked(pickImageFiles);
const mockPickBase64Files = vi.mocked(pickBase64Files);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickImageDestination = vi.mocked(pickImageDestination);

const completedOutcome = {
  kind: "completed",
  path: "C:\\images\\photo.png",
  outputPath: "C:\\staging\\batch-0\\photo.base64.txt",
  stagedFileId: "staged-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 2732,
  format: "png",
  width: 100,
  height: 80,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickImageFiles.mockResolvedValue(null);
  mockPickBase64Files.mockResolvedValue(null);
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
  __resetImageBase64StoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageBase64Page />
    </ToastProvider>,
  );

describe("Base64 Conversion", () => {
  it("encodes a queued image as a data URI", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\images\\photo.png"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add images/i }));
    await waitFor(() => expect(screen.getByText("photo.png")).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /encode 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          paths: ["C:\\images\\photo.png"],
          request: { op: "base64_encode" },
        }),
      );
    });
  });

  it("switches to decode, clears the queue and decodes a text file", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\images\\photo.png"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add images/i }));
    await waitFor(() => expect(screen.getByText("photo.png")).toBeDefined());

    fireEvent.change(screen.getByRole("combobox"), { target: { value: "decode" } });
    await waitFor(() => expect(screen.queryByText("photo.png")).toBeNull());

    mockPickBase64Files.mockResolvedValue(["C:\\text\\image.base64.txt"]);
    fireEvent.click(screen.getByRole("button", { name: /add base64 files/i }));
    await waitFor(() => expect(screen.getByText("image.base64.txt")).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /decode 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          paths: ["C:\\text\\image.base64.txt"],
          request: { op: "base64_decode" },
        }),
      );
    });
  });

  it("rejects a text file in encode mode", async () => {
    mockPickImageFiles.mockResolvedValue(["C:\\text\\image.txt"]);
    renderPage();
    fireEvent.click(screen.getByRole("button", { name: /add images/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/cannot be encoded as base64/i);
    expect(screen.queryByText("image.txt")).toBeNull();
  });
});
