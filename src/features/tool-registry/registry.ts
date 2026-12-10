import type { ToolCategory, ToolCategoryId, ToolDefinition } from "./types";

/**
 * Category labels — only categories with real content exist.
 * New tools extend this map together with ToolCategoryId in types.ts.
 */
const CATEGORY_LABELS: Record<ToolCategoryId, string> = {
  system: "System",
  files: "Files",
  documents: "Documents",
};

export function getCategoryLabel(id: ToolCategoryId): ToolCategory["label"] {
  return CATEGORY_LABELS[id];
}

/**
 * Tool registration: one import line per tool + one array entry.
 * Nothing else in the app touches tool modules.
 */
import { tool as aboutTool } from "../tools/about";
import { tool as batchRenameTool } from "../tools/batch-rename";
import { officeToPdfTool, pdfToWordTool } from "../tools/docs-convert";
import { tool as fileHashTool } from "../tools/file-hash";
import { tool as imageConvertTool } from "../tools/image-convert";
import { tool as pdfEssentialsTool } from "../tools/pdf-essentials";
import { tool as pdfAdvancedTool } from "../tools/pdf-advanced";

export const TOOLS: ToolDefinition[] = [
  fileHashTool,
  imageConvertTool,
  batchRenameTool,
  pdfEssentialsTool,
  pdfAdvancedTool,
  officeToPdfTool,
  pdfToWordTool,
  aboutTool,
];

export function getTool(id: string): ToolDefinition | undefined {
  return TOOLS.find((tool) => tool.id === id);
}
