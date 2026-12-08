import { FileCog } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import PdfAdvancedPage from "./PdfAdvanced";

export const tool: ToolDefinition = {
  id: "pdf-advanced",
  name: "PDF Advanced",
  description:
    "Edit PDF metadata, convert to text/HTML, password-protect or unlock, stamp page numbers and watermarks, compress and repair — all locally",
  category: "documents",
  icon: FileCog,
  keywords: [
    "pdf",
    "metadata",
    "convert",
    "text",
    "html",
    "password",
    "protect",
    "encrypt",
    "unlock",
    "decrypt",
    "page numbers",
    "watermark",
    "stamp",
    "compress",
    "repair",
  ],
  routePath: "/tools/pdf-advanced",
  load: async () => ({ default: PdfAdvancedPage }),
};
