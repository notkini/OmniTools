import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import PdfEssentialsPage, { __resetPdfQueueStoreForTests } from "./PdfEssentials";
import { ToastProvider } from "../../../components/feedback/Toast";

// Mock the invoke and listen adapters (same pattern as ImageConvert tests).
vi.mock("../../../shared/fs/invoke", () => ({
  tauriInvokeAdapter: vi.fn(),
  tauriListenAdapter: vi.fn(),
  pickDirectory: vi.fn(),
  pickPdfFiles: vi.fn(),
  pickPdfDestination: vi.fn(),
}));

import {
  tauriInvokeAdapter,
  tauriListenAdapter,
  pickPdfFiles,
  pickPdfDestination,
  pickDirectory,
} from "../../../shared/fs/invoke";

const mockInvoke = vi.mocked(tauriInvokeAdapter);
const mockListen = vi.mocked(tauriListenAdapter);
const mockPickPdfFiles = vi.mocked(pickPdfFiles);
const mockPickPdfDestination = vi.mocked(pickPdfDestination);
const mockPickDirectory = vi.mocked(pickDirectory);

/** Wire fixtures — mirror the Rust serde shapes exactly (camelCase fields). */
const splitOutcomes = (stagedIdPrefix: string) => [
  {
    kind: "completed",
    path: "C:\\docs\\report.pdf",
    outputs: [
      {
        stagedFileId: `${stagedIdPrefix}-0`,
        outputPath: "C:\\staging\\batch\\report_pages-1-2.pdf",
        label: "pages 1-2",
        pageCount: 2,
      },
      {
        stagedFileId: `${stagedIdPrefix}-1`,
        outputPath: "C:\\staging\\batch\\report_page-5.pdf",
        label: "page 5",
        pageCount: 1,
      },
    ],
  },
];

const mergeResult = {
  kind: "completed",
  outputPath: "C:\\staging\\batch\\merged.pdf",
  stagedFileId: "staged-merged",
  pageCount: 5,
  skipped: [],
} as const;

beforeEach(() => {
  vi.clearAllMocks();
  mockListen.mockResolvedValue(vi.fn());
  mockPickPdfFiles.mockResolvedValue(null);
  mockPickPdfDestination.mockResolvedValue(null);
  mockPickDirectory.mockResolvedValue(null);
  mockInvoke.mockImplementation((command: string) => {
    if (command === "pdf_info") {
      return Promise.resolve({ pageCount: 5 });
    }
    if (command === "pdf_merge") {
      return Promise.resolve(mergeResult);
    }
    if (command === "discard_staged") {
      return Promise.resolve(1);
    }
    return Promise.resolve();
  });
});

afterEach(() => {
  // clearAllMocks (not resetAllMocks): keep implementations alive until the
  // next test's beforeEach. A state update from a passive effect can land
  // after the test body ends; resetting to `undefined` would make the mocked
  // promise-returning adapter throw instead of resolving.
  vi.clearAllMocks();
  __resetPdfQueueStoreForTests();
});

const renderWithProviders = (ui: React.ReactElement) => {
  return render(<ToastProvider>{ui}</ToastProvider>);
};

async function selectOp_viaDropdown(op: "merge" | "split" | "extract" | "rotate" | "reorder") {
  // The operation select is the single combobox above the spec fields.
  const combo = screen.getAllByRole("combobox").find((el) =>
    (el as HTMLSelectElement).textContent?.includes("Merge —"),
  ) as HTMLSelectElement;
  fireEvent.change(combo, { target: { value: op } });
}

async function addPdfFiles(paths: string[]) {
  mockPickPdfFiles.mockResolvedValue(paths);
  fireEvent.click(screen.getByRole("button", { name: /add pdfs/i }));
  await waitFor(() => {
    expect(screen.getAllByText("report.pdf").length).toBeGreaterThan(0);
  });
}

describe("PDF Essentials — operation selection", () => {
  it("renders with merge as the default operation", () => {
    renderWithProviders(<PdfEssentialsPage />);
    expect(screen.getByRole("button", { name: /add pdfs to merge/i })).toBeDefined();
    const mergeButton = screen.getByRole("button", { name: "Merge 0 PDFs" });
    expect((mergeButton as HTMLButtonElement).disabled).toBe(true);
  });

  it("switching to split shows ranges and mode fields", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    expect(screen.getByText("Page ranges")).toBeDefined();
    expect(screen.getByText("Split into")).toBeDefined();
  });

  it("shows the new-page-order field for reorder", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("reorder");
    expect(screen.getByText("New page order")).toBeDefined();
  });
});

describe("PDF Essentials — input validation", () => {
  it("refuses non-PDF files with an explicit message", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    mockPickPdfFiles.mockResolvedValue(["C:\\downloads\\photo.png"]);
    fireEvent.click(screen.getByRole("button", { name: /add pdfs to merge/i }));
    await waitFor(() => {
      expect(mockInvoke).not.toHaveBeenCalled();
    });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/not allowed/i);
  });

  it("merge stays blocked until two PDFs are added", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    const mergeButton = screen.getByRole("button", { name: "Merge 1 PDF" });
    expect((mergeButton as HTMLButtonElement).disabled).toBe(true);
  });

  it("blocks split without a ranges spec — invoke never happens", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).not.toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.anything(),
      );
    });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toMatch(/page specification/i);
  });
});

describe("PDF Essentials — merge flow", () => {
  it("invokes pdf_merge with paths and skipInvalidSoftly, then offers save", async () => {
    mockPickPdfDestination.mockResolvedValue("C:\\out\\merged.pdf");
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    mockPickPdfFiles.mockResolvedValue(["C:\\docs\\other.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: /add pdfs to merge/i }));
    await waitFor(() => {
      expect(screen.getByText("other.pdf")).toBeDefined();
    });

    fireEvent.click(screen.getByRole("button", { name: "Merge 2 PDFs" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("pdf_merge", {
        paths: ["C:\\docs\\report.pdf", "C:\\docs\\other.pdf"],
        skipInvalidSoftly: false,
      });
    });

    // The honest result: real name, real page count, real save action.
    expect(await screen.findByText(/merged.pdf · 5 pages/i)).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: /save merged pdf/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-merged",
        destination: "C:\\out\\merged.pdf",
      });
    });
  });

  it("passes skipInvalidSoftly when the checkbox is checked", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf", "C:\\docs\\other.pdf"]);
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.click(screen.getByRole("button", { name: "Merge 2 PDFs" }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_merge",
        expect.objectContaining({ skipInvalidSoftly: true }),
      );
    });
  });

  it("lists every skipped file honestly after a soft-skip merge", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_merge") {
        return Promise.resolve({
          kind: "completed",
          outputPath: "C:\\staging\\merged.pdf",
          stagedFileId: "staged-merged",
          pageCount: 2,
          skipped: [
            {
              path: "C:\\docs\\encrypted.pdf",
              error: { code: "invalid_input", message: "password-protected PDFs are not supported" },
            },
          ],
        });
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf", "C:\\docs\\encrypted.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: "Merge 2 PDFs" }));
    const status = await screen.findByRole("status");
    expect(status.textContent).toMatch(/skipped encrypted\.pdf/i);
    expect(status.textContent).toMatch(/password-protected/i);
  });

  it("renders per-file failure reasons when the merge fails hard", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_merge") {
        return Promise.reject({
          error: { code: "invalid_input", message: "cannot merge — a file could not be read" },
          failures: [
            {
              path: "C:\\docs\\encrypted.pdf",
              error: { code: "invalid_input", message: "password-protected PDFs are not supported" },
            },
          ],
        });
      }
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf", "C:\\docs\\encrypted.pdf"]);
    fireEvent.click(screen.getByRole("button", { name: "Merge 2 PDFs" }));
    const alerts = await screen.findAllByRole("alert");
    const joined = alerts.map((el) => el.textContent ?? "").join("\n");
    expect(joined).toMatch(/cannot merge/i);
    expect(joined).toMatch(/password-protected/i);
  });

  it("reorders the merge list with move buttons", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await addPdfFiles(["C:\\docs\\report.pdf", "C:\\docs\\other.pdf"]);
    const rows = screen
      .getAllByRole("listitem")
      .filter((item) => item.getAttribute("title")?.includes("C:\\docs\\") ?? false);
    expect(rows.length).toBe(2);
    expect(rows[0]!.getAttribute("title")).toContain("report.pdf");
    fireEvent.click(screen.getByRole("button", { name: "Move report.pdf up" }));
    // Moving the first entry up is a no-op — order unchanged.
    expect(screen.getByText("report.pdf")).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Move other.pdf up" }));
    const rowsAfter = screen
      .getAllByRole("listitem")
      .filter((item) => item.getAttribute("title")?.includes("C:\\docs\\") ?? false);
    expect(rowsAfter[0]!.getAttribute("title")).toContain("other.pdf");
  });
});

describe("PDF Essentials — batch operations", () => {
  it("invokes pdf_batch_files with the split wire shape", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve(splitOutcomes("staged"));
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    await addPdfFiles(["C:\\docs\\report.pdf"]);

    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3,5/i), {
      target: { value: "1-2,5" },
    });
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));

    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          jobId: expect.any(String),
          paths: ["C:\\docs\\report.pdf"],
          op: { op: "split", ranges: "1-2,5", mode: "range" },
        }),
      );
    });

    // Each staged output gets its own save button, labeled with its name.
    const savePages = await screen.findByRole("button", {
      name: /save report_pages-1-2\.pdf \(pages 1-2\)/i,
    });
    expect(savePages).toBeDefined();
    expect(
      screen.getByRole("button", { name: /save report_page-5\.pdf \(page 5\)/i }),
    ).toBeDefined();

    mockPickPdfDestination.mockResolvedValue("C:\\out\\report_pages-1-2.pdf");
    fireEvent.click(savePages);
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("save_converted", {
        stagedFileId: "staged-0",
        destination: "C:\\out\\report_pages-1-2.pdf",
      });
    });
  });

  it("splits one file per page when the mode selects it", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve(splitOutcomes("staged"));
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    // The "Split into" select is the second combobox.
    fireEvent.change(screen.getAllByRole("combobox")[1]!, { target: { value: "page" } });
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3,5/i), { target: { value: "2" } });
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "split", ranges: "2", mode: "page" },
        }),
      );
    });
  });

  it("invokes rotate with degrees and the page spec", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve([]);
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("rotate");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    // Two comboboxes exist after switching: [0] the operation select,
    // [1] the rotation select.
    fireEvent.change(screen.getAllByRole("combobox")[1]!, { target: { value: "180" } });
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3, 8/i), { target: { value: "2-3" } });
    fireEvent.click(screen.getByRole("button", { name: /rotate 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "rotate", degrees: 180, pages: "2-3" },
        }),
      );
    });
  });

  it("invokes reorder with the full permutation spec", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve([]);
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("reorder");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 3,1,2,4/i), {
      target: { value: "reverse" },
    });
    fireEvent.click(screen.getByRole("button", { name: /reorder 1 file/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith(
        "pdf_batch_files",
        expect.objectContaining({
          op: { op: "reorder", order: "reverse" },
        }),
      );
    });
  });

  it("shows real page counts from pdf_info on queue rows", async () => {
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("extract");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    expect(await screen.findByText(/PDF · 5 pages/i)).toBeDefined();
  });

  it("discards staged outputs on Clear", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve(splitOutcomes("staged"));
      if (command === "discard_staged") return Promise.resolve(2);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3,5/i), { target: { value: "1-2,5" } });
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));
    await screen.findByRole("button", { name: /save report_page-5\.pdf/i });
    fireEvent.click(screen.getByRole("button", { name: /clear/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("discard_staged", {
        stagedFileIds: ["staged-0", "staged-1"],
      });
    });
  });

  it("calls pdf_cancel through the store while running", async () => {
    let resolveBatch: ((value: unknown) => void) | null = null;
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") {
        return new Promise((resolve) => {
          resolveBatch = resolve as (value: unknown) => void;
        });
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3,5/i), { target: { value: "1-2" } });
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));
    // While the batch promise is pending, the queue is running.
    await waitFor(() => {
      expect(screen.getByRole("button", { name: /cancel/i })).toBeDefined();
    });
    fireEvent.click(screen.getByRole("button", { name: /cancel/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("pdf_cancel", { jobId: expect.any(String) });
    });
    (resolveBatch as unknown) && resolveBatch!([]);
  });
});

describe("PDF Essentials — save all", () => {
  it("saves every ready output through save_all_converted", async () => {
    mockInvoke.mockImplementation((command: string) => {
      if (command === "pdf_info") return Promise.resolve({ pageCount: 5 });
      if (command === "pdf_batch_files") return Promise.resolve(splitOutcomes("staged"));
      if (command === "save_all_converted") {
        return Promise.resolve([
          { kind: "saved", stagedFileId: "staged-0" },
          { kind: "saved", stagedFileId: "staged-1" },
        ]);
      }
      if (command === "discard_staged") return Promise.resolve(1);
      return Promise.resolve();
    });
    mockPickDirectory.mockResolvedValue("C:\\out");
    renderWithProviders(<PdfEssentialsPage />);
    await selectOp_viaDropdown("split");
    await addPdfFiles(["C:\\docs\\report.pdf"]);
    fireEvent.change(screen.getByPlaceholderText(/e\.g\. 1-3,5/i), { target: { value: "1-2,5" } });
    fireEvent.click(screen.getByRole("button", { name: /split 1 file/i }));
    fireEvent.click(await screen.findByRole("button", { name: /save all \(2\)/i }));
    await waitFor(() => {
      expect(mockInvoke).toHaveBeenCalledWith("save_all_converted", {
        destDir: "C:\\out",
        stagedFileIds: ["staged-0", "staged-1"],
      });
    });
    await waitFor(() => {
      expect(mockPickPdfDestination).not.toHaveBeenCalled();
    });
  });
});
