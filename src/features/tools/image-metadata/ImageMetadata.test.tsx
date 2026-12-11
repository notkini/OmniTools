import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import ImageMetadataPage, {
  __resetImageMetadataStoreForTests,
} from "./ImageMetadata";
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
  path: "C:\\images\\photo.jpg",
  outputPath: "C:\\staging\\batch-0\\photo-stripped.jpg",
  stagedFileId: "staged-0",
  inputSizeBytes: 2048,
  outputSizeBytes: 1800,
  format: "jpeg",
  width: 100,
  height: 80,
};

const jpegReport = {
  path: "C:\\images\\photo.jpg",
  format: "jpeg",
  width: 100,
  height: 80,
  fileSizeBytes: 2048,
  entries: [{ group: "EXIF", key: "Make", value: "CameraCo" }],
  strippable: true,
  note: null,
  error: null,
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickImageFiles.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockPickImageDestination.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string, args?: Record<string, unknown>) => {
    if (command === "image_metadata") {
      const paths = (args?.paths as string[] | undefined) ?? [];
      return Promise.resolve(
        paths.map((path) =>
          path.endsWith(".avif")
            ? {
                ...jpegReport,
                path,
                format: "avif",
                entries: [],
                strippable: false,
                error: {
                  code: "invalid_input",
                  message: "AVIF dimensions cannot be read: no AV1 decoder is bundled",
                },
              }
            : { ...jpegReport, path },
        ),
      );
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
  __resetImageMetadataStoreForTests();
});

const renderPage = () =>
  render(
    <ToastProvider>
      <ImageMetadataPage />
    </ToastProvider>,
  );

async function addImages(paths: string[], firstVisible: string) {
  mockPickImageFiles.mockResolvedValue(paths);
  renderPage();
  fireEvent.click(screen.getByRole("button", { name: /add images to inspect/i }));
  await waitFor(() => expect(screen.getByText(firstVisible)).toBeDefined());
}

describe("Metadata Inspector", () => {
  it("reads metadata on add and shows real entries", async () => {
    await addImages(["C:\\images\\photo.jpg"], "photo.jpg");
    expect(await screen.findByText("EXIF · Make")).toBeDefined();
    expect(screen.getByText("CameraCo")).toBeDefined();
    expect(mockInvoke).toHaveBeenCalledWith("image_metadata", {
      paths: ["C:\\images\\photo.jpg"],
    });
  });

  it("strips metadata to a staged copy", async () => {
    await addImages(["C:\\images\\photo.jpg"], "photo.jpg");
    await screen.findByText("EXIF · Make");
    fireEvent.click(screen.getByRole("button", { name: /strip metadata 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "imageex_batch_files",
        expect.objectContaining({ request: { op: "metadata_strip" } }),
      );
    });
  });

  it("disables exporting when the keep toggle is off", async () => {
    await addImages(["C:\\images\\photo.jpg"], "photo.jpg");
    await screen.findByText("EXIF · Make");
    const toggle = screen.getByLabelText(/remove metadata from exported copies/i);
    fireEvent.click(toggle);
    const button = screen.getByRole("button", { name: /strip metadata 1 file/i });
    expect((button as HTMLButtonElement).disabled).toBe(true);
  });

  it("shows per-file errors for formats that cannot be inspected", async () => {
    await addImages(["C:\\images\\scan.avif"], "scan.avif");
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/no av1 decoder is bundled/i);
  });
});
