import { FileText } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import PdfEssentialsPage from "./PdfEssentials";

export const tool: ToolDefinition = {
  id: "pdf-essentials",
  name: "PDF Essentials",
  description:
    "Merge PDFs, split pages out, extract or rotate/reorder pages — all locally",
  category: "documents",
  icon: FileText,
  keywords: ["pdf", "merge", "split", "extract", "rotate", "reorder", "pages"],
  routePath: "/tools/pdf-essentials",
  load: async () => ({ default: PdfEssentialsPage }),
};
