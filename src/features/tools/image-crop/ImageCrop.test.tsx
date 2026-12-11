import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageCropPage, { __resetImageCropStoreForTests } from "./ImageCrop";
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
  outputPath: "C:\\staging\\batch-0\\photo-cropped.png",
  stagedFileId: "staged-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 1024,
  format: "png",
  width: 50,
  height: 40,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickImageFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickImageDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "imageex_crop_preview") {
      return Promise.resolve("data:image/png;base64,AAAA");
    }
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
  __resetImageCropStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageCropPage />
    </ToastProvider>,
  );

async function addPhoto() {
  mockPickImageFiles.mockResolvedValue(["C:\\images\\photo.png"]);
  renderPage();
  fireEvent.click(screen.getByRole("button", { name: /add images/i }));
  await waitFor(() => expect(screen.getByText("photo.png")).toBeDefined());
}

describe("Image Crop", () => {
  it("requests a real Rust preview for the first queued image", async () => {
    await addPhoto();
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_crop_preview",
        expect.objectContaining({
          path: "C:\\images\\photo.png",
          crop: expect.objectContaining({ mode: "free", x: 0, y: 0, width: 100, height: 100 }),
        }),
      );
    });
    await waitFor(() => {
      expect(document.querySelector("img.image-preview")).not.toBeNull();
    });
  });

  it("sends a free-rectangle crop request", async () => {
    await addPhoto();
    fireEvent.click(screen.getByRole("button", { name: /crop 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          request: {
            op: "crop",
            crop: {
              mode: "free",
              x: 0,
              y: 0,
              width: 100,
              height: 100,
              aspectWidth: 1,
              aspectHeight: 1,
              anchor: "center",
            },
          },
        }),
      );
    });
  });

  it("switches to a fixed 16:9 aspect ratio anchored bottom-right", async () => {
    await addPhoto();
    const modeSelect = screen.getAllByRole("combobox")[0]!;
    fireEvent.change(modeSelect, { target: { value: "aspect" } });
    fireEvent.change(screen.getByLabelText("Aspect ratio"), { target: { value: "16:9" } });
    fireEvent.change(screen.getAllByRole("combobox")[2]!, {
      target: { value: "bottom_right" },
    });
    fireEvent.click(screen.getByRole("button", { name: /crop 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          request: {
            op: "crop",
            crop: expect.objectContaining({
              mode: "aspect",
              aspectWidth: 16,
              aspectHeight: 9,
              anchor: "bottom_right",
            }),
          },
        }),
      );
    });
  });

  it("blocks a crop that leaves the image", async () => {
    await addPhoto();
    fireEvent.change(screen.getByLabelText("Width %"), { target: { value: "150" } });
    fireEvent.click(screen.getByRole("button", { name: /crop 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/cannot exceed 100%/i);
    expect(
      mockInvoke.mock.calls.some(([command]) => command === "imageex_batch_files"),
    ).toBe(false);
  });
});
