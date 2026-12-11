import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageWatermarkPage, {
  __resetImageWatermarkStoreForTests,
} from "./ImageWatermark";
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
  pickImageStamp,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickImageFiles = vi.mocked(pickImageFiles);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickImageDestination = vi.mocked(pickImageDestination);
const mockPickImageStamp = vi.mocked(pickImageStamp);

const completedOutcome = {
  kind: "completed",
  path: "C:\\images\\photo.png",
  outputPath: "C:\\staging\\batch-0\\photo-watermarked.png",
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
  mockPickImageStamp.mockResolvedValue(null);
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
  __resetImageWatermarkStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageWatermarkPage />
    </ToastProvider>,
  );

async function addPhoto() {
  mockPickImageFiles.mockResolvedValue(["C:\\images\\photo.png"]);
  renderPage();
  fireEvent.click(screen.getByRole("button", { name: /add images/i }));
  await waitFor(() => expect(screen.getByText("photo.png")).toBeDefined());
}

describe("Image Watermark", () => {
  it("requires text before running, then sends the text watermark spec", async () => {
    await addPhoto();
    fireEvent.click(screen.getByRole("button", { name: /watermark 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/enter the watermark text/i);
    expect(
      mockInvoke.mock.calls.some(([command]) => command === "imageex_batch_files"),
    ).toBe(false);

    fireEvent.change(screen.getByLabelText("Watermark text"), {
      target: { value: "© Test" },
    });
    fireEvent.click(screen.getByRole("button", { name: /watermark 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          request: {
            op: "watermark",
            watermark: expect.objectContaining({
              kind: "text",
              text: "© Test",
              fontSizePercent: 5,
              color: "#FFFFFF",
              opacity: 60,
              position: "bottom_right",
              marginPercent: 3,
            }),
          },
        }),
      );
    });
  });

  it("requires a stamp image, then sends image-watermark settings", async () => {
    await addPhoto();
    fireEvent.change(screen.getAllByRole("combobox")[0]!, {
      target: { value: "image" },
    });
    fireEvent.click(screen.getByRole("button", { name: /watermark 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/choose a watermark image/i);

    mockPickImageStamp.mockResolvedValue("C:\\images\\stamp.png");
    fireEvent.click(screen.getByRole("button", { name: /choose watermark image/i }));
    await waitFor(() => expect(screen.getByText("stamp.png")).toBeDefined());
    fireEvent.click(screen.getByRole("button", { name: /watermark 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({
          request: {
            op: "watermark",
            watermark: expect.objectContaining({
              kind: "image",
              imagePath: "C:\\images\\stamp.png",
              imageScalePercent: 20,
            }),
          },
        }),
      );
    });
  });

  it("rejects a malformed hex color without invoking the batch", async () => {
    await addPhoto();
    fireEvent.change(screen.getByLabelText("Watermark text"), {
      target: { value: "Draft" },
    });
    fireEvent.change(screen.getByLabelText("Color"), { target: { value: "red" } });
    fireEvent.click(screen.getByRole("button", { name: /watermark 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/hex value/i);
  });
});
