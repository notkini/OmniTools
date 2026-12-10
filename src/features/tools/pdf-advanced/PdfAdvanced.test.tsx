import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import PdfAdvancedPage, {
  __resetPdfAdvancedQueueStoreForTests,
} from "./PdfAdvanced";
import { ToastProvider } from "../../../components/feedback/Toast";

// Mock the invoke and listen adapters (same pattern as PdfEssentials tests).
vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickDirectory: vi.fn(),
  pickPdfFiles: vi.fn(),
  pickDocumentDestination: vi.fn(),
  pickImageStamp: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickPdfFiles,
  pickDocumentDestination,
  pickImageStamp,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickPdfFiles = vi.mocked(pickPdfFiles);
const mockPickDocumentDestination = vi.mocked(pickDocumentDestination);
const mockPickImageStamp = vi.mocked(pickImageStamp);

/** Wire fixture for `pdf_read_metadata` (Rust `PdfMetadataView`, camelCase). */
const metadataView = {
  pageCount: 2,
  encrypted: false,
  version: "1.7",
  title: "Annual Report",
  author: null,
  subject: null,
  keywords: null,
  creator: "OmniTools",
  producer: null,
  creationDate: "D:20260109",
  modificationDate: null,
};

/** Wire fixtures for batch outcomes — mirrors the Rust serde shapes. */
const singleOutputOutcomes = (label: string, suffix: string) => [
  {
    kind: "completed",
    path: "C:\\docs\\report.pdf",
    outputs: [
      {
        stagedFileId: "staged-0",
        outputPath: `C:\\staging\\batch\\report${suffix}`,
        label,
        pageCount: 2,
      },
    ],
  },
];

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickPdfFiles.mockResolvedValue(null);
  mockPickDocumentDestination.mockResolvedValue(null);
  mockPickImageStamp.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "pdf_read_metadata") {
      return Promise.resolve(metadataView);
    }
    if (command === "discard_staged") {
      return Promise.resolve(1);
    }
    return Promise.resolve();
  });
});

afterEach(() => {
  // Keep implementations alive past the test body so a late passive effect
  // still gets a promise from the mocked adapter.
  vi.clearAllMocks();
  __resetPdfAdvancedQueueStoreForTests();
});

const renderWithProviders = (ui: React.ReactElement) => {
  return render(<ToastProvider>{ui}</ToastProvider>);
};

async function selectOp(op: string) {
  // The operation combobox is the one whose options mention "Metadata —".
  const combo = screen
    .getAllByRole("combobox")
    .find((el) => (el as HTMLSelectElement).textContent?.includes("Metadata —")) as
    HTMLSelectElement;
  fireEvent.change(combo, { target: { value: op } });
}

async function addPdfFiles(paths: string[]) {
  mockPickPdfFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add pdfs/i }));
  await waitFor(() => {
    expect(screen.getAllByText("report.pdf").length).toBeGreaterThan(0);
  });
}

describe("PDF Advanced — operation selection", () => {
  it("renders with metadata as the default operation", () => {
    renderWithProviders(<PdfAdvancedPage />);
    expect(screen.getByRole("button", { name: /add pdfs/i })).toBeDefined();
    const runButton = screen.getByRole("button", { name: /edit metadata/i });
    expect((runButton as HTMLButtonElement).disabled).toBe(true);
  });

  it("switching operations shows the matching option panel", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("protect");
    expect(screen.getByText("Open password (user)")).toBeDefined();
    await selectOp("compress");
    expect(screen.getByText(/prunes unused objects/i)).toBeDefined();
    await selectOp("repair");
    expect(screen.getByText(/copies the file first/i)).toBeDefined();
  });
});

describe("PDF Advanced — input validation", () => {
  it("refuses non-PDF files with an explicit message", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    mockPickPdfFiles.mockResolvedValue(["C:\\downloads\\photo.png"]);
    fireEvent.click(screen.getByRole("button", { name: /add pdfs/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not allowed/i);
  });

  it("blocks metadata edits while every field is empty — invoke never happens", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /edit metadata/i }));
    await waitFor(() => {
      expect(mockInvoke).not.toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.anything(),
      );
    });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/at least one metadata field/i);
  });
});

describe("PDF Advanced — metadata inspection", () => {
  it("reads metadata for queued files and shows real fields", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("pdf_read_metadata", {
        path: "C:\\docs\\report.pdf",
      });
    });
    const info = await screen.findByText(/2 pages/i);
    expect(info.textContent).toMatch(/version 1\.7/);
  });

  it("surfaces the encrypted flag as a badge", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_read_metadata") {
        return Promise.resolve({ ...metadataView, encrypted: true });
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    const info = await screen.findByText(/password-protected/i);
    expect(info.textContent).toMatch(/report\.pdf/);
  });

  it("sends only the filled metadata fields on the wire", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(singleOutputOutcomes("metadata", "_meta.pdf"));
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText("Title"), {
      target: { value: "New Title" },
    });
    fireEvent.click(screen.getByRole("button", { name: /edit metadata/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          jobId: expect.any(String),
          paths: ["C:\\docs\\report.pdf"],
          op: { op: "metadata", title: "New Title" },
        }),
      );
    });
  });
});

describe("PDF Advanced — convert", () => {
  it("converts to text by default and reports the wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("extracted text", "_text.txt"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("convert");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /convert — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "convert", format: "text" },
        }),
      );
    });
    expect(
      await screen.findByRole("button", {
        name: /save report_text\.txt/i,
      }),
    ).toBeDefined();
  });

  it("switches format to HTML on the wire", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("extracted html", "_converted.html"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("convert");
    const formatCombo = screen
      .getAllByRole("combobox")
      .find((el) =>
        (el as HTMLSelectElement).textContent?.includes("Plain text"),
      ) as HTMLSelectElement;
    fireEvent.change(formatCombo, { target: { value: "html" } });
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /convert — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "convert", format: "html" },
        }),
      );
    });
  });
});

describe("PDF Advanced — password protect", () => {
  it("blocks a mismatched confirmation before anything is sent", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("protect");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText("Open password (user)"), {
      target: { value: "hunter2" },
    });
    fireEvent.change(screen.getByLabelText("Confirm open password"), {
      target: { value: "hunter3" },
    });
    fireEvent.click(screen.getByRole("button", { name: /protect — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).not.toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.anything(),
      );
    });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/do not match/i);
    expect(alert.textContent).not.toMatch(/hunter/);
  });

  it("blocks an empty open password", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("protect");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /protect — 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/open \(user\) password/i);
  });

  it("sends the permissions wire shape with matching passwords", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("protected", "_protected.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("protect");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText("Open password (user)"), {
      target: { value: "hunter2" },
    });
    fireEvent.change(screen.getByLabelText("Confirm open password"), {
      target: { value: "hunter2" },
    });
    // Default permissions: print + copy allowed, modification denied.
    fireEvent.click(screen.getByRole("button", { name: /protect — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: {
            op: "protect",
            options: {
              password: "hunter2",
              ownerPassword: "",
              allowPrint: true,
              allowCopy: true,
              allowModify: false,
            },
          },
        }),
      );
    });
    // The confirmation UI must never echo the password. Toasts may already
    // have auto-dismissed, so check whatever is on screen.
    const alerts = screen.queryAllByRole("alert");
    for (const alert of alerts) {
      expect(alert.textContent).not.toMatch(/hunter2/);
    }
    expect(document.body.textContent).not.toContain("hunter2");
  });
});

describe("PDF Advanced — unlock", () => {
  it("blocks an empty password — no guessing, no cracking", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("unlock");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /unlock — 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/enter the document's password/i);
  });

  it("sends the unlock wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("unlocked", "_unlocked.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("unlock");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText("Document password"), {
      target: { value: "hunter2" },
    });
    fireEvent.click(screen.getByRole("button", { name: /unlock — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "unlock", password: "hunter2" },
        }),
      );
    });
  });
});

describe("PDF Advanced — page numbers", () => {
  it("requires the {n} token in the format", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("page_numbers");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText(/number format/i), {
      target: { value: "Page Twelve" },
    });
    fireEvent.click(screen.getByRole("button", { name: /number — 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/\{n\} token/i);
  });

  it("sends the page_numbers wire shape with defaults", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("numbered", "_numbered.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("page_numbers");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /number — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: {
            op: "page_numbers",
            format: "{n}",
            start: 1,
            fontSize: 11,
            position: "bottom_center",
            marginPt: 24,
          },
        }),
      );
    });
  });
});

describe("PDF Advanced — watermark", () => {
  it("blocks an empty text stamp before invoking", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("watermark");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /watermark — 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/watermark text/i);
  });

  it("sends the text watermark wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("watermarked", "_watermarked.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("watermark");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByLabelText(/watermark text/i), {
      target: { value: "CONFIDENTIAL" },
    });
    fireEvent.click(screen.getByRole("button", { name: /watermark — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: {
            op: "watermark",
            kind: "text",
            text: "CONFIDENTIAL",
            imagePath: "",
            color: "dark_gray",
            fontSize: 48,
            scalePercent: 50,
            opacityPercent: 50,
            rotationDegrees: 45,
            position: "center",
            marginPt: 0,
          },
        }),
      );
    });
  });

  it("blocks the image stamp until a PNG/JPEG is picked", async () => {
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("watermark");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    const kindCombo = screen
      .getAllByRole("combobox")
      .find((el) =>
        (el as HTMLSelectElement).textContent?.includes("Image (PNG"),
      ) as HTMLSelectElement;
    fireEvent.change(kindCombo, { target: { value: "image" } });
    fireEvent.click(screen.getByRole("button", { name: /watermark — 1 file/i }));
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/png or jpeg/i);
  });

  it("picks a stamp image and sends it on the wire", async () => {
    mockPickImageStamp.mockResolvedValue("C:\\art\\stamp.png");
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("watermarked", "_watermarked.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("watermark");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    const kindCombo = screen
      .getAllByRole("combobox")
      .find((el) =>
        (el as HTMLSelectElement).textContent?.includes("Image (PNG"),
      ) as HTMLSelectElement;
    fireEvent.change(kindCombo, { target: { value: "image" } });
    fireEvent.click(screen.getByRole("button", { name: /choose image/i }));
    await screen.findByText("C:\\art\\stamp.png");
    fireEvent.click(screen.getByRole("button", { name: /watermark — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: expect.objectContaining({
            op: "watermark",
            kind: "image",
            imagePath: "C:\\art\\stamp.png",
          }),
        }),
      );
    });
  });
});

describe("PDF Advanced — compress and repair", () => {
  it("sends the compress wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("compressed", "_compressed.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("compress");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /compress — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          jobId: expect.any(String),
          paths: ["C:\\docs\\report.pdf"],
          op: { op: "compress" },
        }),
      );
    });
  });

  it("sends the repair wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("repaired", "_repaired.pdf"),
        );
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("repair");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /repair — 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "repair" },
        }),
      );
    });
  });
});

describe("PDF Advanced — saving staged outputs", () => {
  it("saves a staged output through the shared flow", async () => {
    mockPickDocumentDestination.mockResolvedValue("C:\\out\\report_text.txt");
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_batch_files") {
        return Promise.resolve(
          singleOutputOutcomes("extracted text", "_text.txt"),
        );
      }
      if (command === "save_converted") {
        return Promise.resolve("C:\\out\\report_text.txt");
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfAdvancedPage />);
    await selectOp("convert");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /convert — 1 file/i }));
    const saveButton = await screen.findByRole("button", {
      name: /save report_text\.txt \(extracted text\)/i,
    });
    fireEvent.click(saveButton);
    await waitFor(() => {
      expect(mockPickDocumentDestination).toHaveBeenCalledWith(
        "report_text.txt",
      );
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-0",
        destination: "C:\\out\\report_text.txt",
      });
    });
    expect(await screen.findByText(/open output location/i)).toBeDefined();
  });
});
