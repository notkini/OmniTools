import { FileDown, FileType } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import OfficeToPdfPage from "./OfficeToPdf";
import PdfToWordPage from "./PdfToWord";

/** Office → PDF: grouped by direction, never one tool per format pair. */
export const officeToPdfTool: ToolDefinition = {
  id: "office-to-pdf",
  name: "Office → PDF",
  description:
    "Convert Word, Excel, PowerPoint, ODF, RTF, TXT and HTML documents to PDF with your local LibreOffice",
  category: "documents",
  icon: FileDown,
  keywords: [
    "office",
    "word",
    "docx",
    "doc",
    "excel",
    "xlsx",
    "xls",
    "powerpoint",
    "pptx",
    "ppt",
    "odt",
    "ods",
    "odp",
    "rtf",
    "txt",
    "html",
    "pdf",
    "convert",
    "libreoffice",
  ],
  routePath: "/tools/office-to-pdf",
  load: async () => ({ default: OfficeToPdfPage }),
};

/** PDF → Word: text-based PDFs only, best-effort layout, no silent OCR. */
export const pdfToWordTool: ToolDefinition = {
  id: "pdf-to-word",
  name: "PDF → Word",
  description:
    "Convert text-based PDFs to Word documents with best-effort layout — entirely on your machine",
  category: "documents",
  icon: FileType,
  keywords: ["pdf", "word", "docx", "convert", "text", "scanned", "ocr", "libreoffice"],
  routePath: "/tools/pdf-to-word",
  load: async () => ({ default: PdfToWordPage }),
};
