import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import OfficeToPdfPage from "./OfficeToPdf";
import PdfToWordPage from "./PdfToWord";
import { __resetDocsQueueStoreForTests } from "./DocsConvert";
import { ToastProvider } from "../../../components/feedback/Toast";

vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickDirectory: vi.fn(),
  pickDocumentDestination: vi.fn(),
  pickOfficeFiles: vi.fn(),
  pickPdfFiles: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickDirectory,
  pickDocumentDestination,
  pickOfficeFiles,
  pickPdfFiles,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickDirectory = vi.mocked(pickDirectory);
const mockPickDocumentDestination = vi.mocked(pickDocumentDestination);
const mockPickOfficeFiles = vi.mocked(pickOfficeFiles);
const mockPickPdfFiles = vi.mocked(pickPdfFiles);

const ENGINE_AVAILABLE = {
  available: true,
  path: "C:\\Program Files\\LibreOffice\\program\\soffice.com",
  version: "LibreOffice 24.2.7.2",
};

const officeOutcome = {
  kind: "completed",
  path: "C:\\docs\\Report.docx",
  outputs: [
    {
      stagedFileId: "staged-doc-1",
      outputPath: "C:\\staging\\Report.pdf",
      label: "PDF · 2 pages",
      pageCount: 2,
    },
  ],
};

const scannedFailure = {
  kind: "failed",
  path: "C:\\docs\\scan.pdf",
  error: {
    code: "invalid_input",
    message:
      "C:\\docs\\scan.pdf: no extractable text layer — this looks like a scanned or image-only PDF. OmniTools will not silently OCR it.",
  },
};

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickOfficeFiles.mockResolvedValue(null);
  mockPickPdfFiles.mockResolvedValue(null);
  mockPickDocumentDestination.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "docs_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
    if (command === "pdf_info") return Promise.resolve({ pageCount: 3 });
    if (command === "discard_staged") return Promise.resolve(1);
    return Promise.resolve();
  });
});

afterEach(() => {
  // Keep implementations alive past the test body so a late passive effect
  // still gets a promise from the mocked adapter.
  vi.clearAllMocks();
  __resetDocsQueueStoreForTests();
});

const renderOffice = () =>
  render(
    <ToastProvider>
      <OfficeToPdfPage />
    </ToastProvider>,
  );

const renderPdf = () =>
  render(
    <ToastProvider>
      <PdfToWordPage />
    </ToastProvider>,
  );

async function addOfficeFiles(paths: string[]) {
  mockPickOfficeFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add office documents/i }));
  await waitFor(() => {
    expect(screen.getAllByText(paths.map((path) => path.split("\\").pop()!)[0]!).length).toBeGreaterThan(0);
  });
}

describe("Office → PDF", () => {
  it("shows an honest banner and blocks conversion when LibreOffice is missing", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "docs_engine_info") {
        return Promise.resolve({
          available: false,
          message:
            "LibreOffice was not found. Install LibreOffice and reopen this tool, or set OMNITOOLS_SOFFICE_PATH.",
        });
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderOffice();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/LibreOffice was not found/i);
    expect(alert.textContent).toMatch(/OMNITOOLS_SOFFICE_PATH/);

    await addOfficeFiles(["C:\\docs\\Report.docx"]);
    const action = screen.getByRole("button", { name: "Convert 1 file" });
    expect((action as HTMLButtonElement).disabled).toBe(true);
    expect(mockInvoke).not.toHaveBeenCalledWith("docs_batch_files", expect.anything());
  });

  it("invokes docs_batch_files with the office_to_pdf wire op, then saves the PDF", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "docs_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
      if (command === "docs_batch_files") return Promise.resolve([officeOutcome]);
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    mockPickDocumentDestination.mockResolvedValue("C:\\out\\Report.pdf");
    renderOffice();

    await screen.findByText(/LibreOffice 24\.2\.7\.2/);
    await addOfficeFiles(["C:\\docs\\Report.docx"]);

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "docs_batch_files",
        expect.objectContaining({
          jobId: expect.any(String),
          paths: ["C:\\docs\\Report.docx"],
          op: "office-to-pdf",
        }),
      );
    });

    const saveButton = await screen.findByRole("button", {
      name: /save Report\.pdf \(PDF · 2 pages\)/i,
    });
    fireEvent.click(saveButton);
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-doc-1",
        destination: "C:\\out\\Report.pdf",
      });
    });
  });

  it("refuses non-office files with an explicit message", async () => {
    renderOffice();
    await screen.findByText(/LibreOffice 24\.2\.7\.2/);

    mockPickOfficeFiles.mockResolvedValue(["C:\\docs\\photo.png"]);
    fireEvent.click(screen.getByRole("button", { name: /add office documents/i }));

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not allowed/i);
    expect(alert.textContent).toMatch(/only Word, Excel, PowerPoint/i);
    expect(mockInvoke).not.toHaveBeenCalledWith("docs_batch_files", expect.anything());
  });
});

describe("PDF → Word", () => {
  it("shows real PDF page counts", async () => {
    renderPdf();
    await screen.findByText(/LibreOffice 24\.2\.7\.2/);

    mockPickPdfFiles.mockResolvedValue(["C:\\docs\\scan.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /add pdfs to convert/i }));

    expect(await screen.findByText("PDF · 3 pages")).toBeDefined();
  });

  it("surfaces the scanned-PDF refusal with OCR guidance", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "docs_engine_info") return Promise.resolve(ENGINE_AVAILABLE);
      if (command === "pdf_info") return Promise.resolve({ pageCount: 1 });
      if (command === "docs_batch_files") return Promise.resolve([scannedFailure]);
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderPdf();

    await screen.findByText(/LibreOffice 24\.2\.7\.2/);
    mockPickPdfFiles.mockResolvedValue(["C:\\docs\\scan.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /add pdfs to convert/i }));
    await screen.findByText("scan.pdf");

    fireEvent.click(screen.getByRole("button", { name: "Convert 1 file" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "docs_batch_files",
        expect.objectContaining({
          paths: ["C:\\docs\\scan.pdf"],
          op: "pdf-to-word",
        }),
      );
    });

    const rowError = await screen.findByText(/no extractable text layer/i);
    expect(rowError.textContent).toMatch(/scanned or image-only/i);
    expect(screen.queryByRole("button", { name: /save .*\.docx/i })).toBeNull();
  });

  it("shows an honest banner when the engine check itself fails", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "docs_engine_info") {
        return Promise.reject({ code: "io", message: "IPC exploded" });
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderPdf();

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/IPC exploded/i);
  });
});
