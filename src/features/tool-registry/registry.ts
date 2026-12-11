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
import { tool as audioCompressTool } from "../tools/audio-compress";
import { tool as audioConvertTool } from "../tools/audio-convert";
import { tool as audioExtractTool } from "../tools/audio-extract";
import { tool as audioMetadataTool } from "../tools/audio-metadata";
import { tool as audioTrimTool } from "../tools/audio-trim";
import { tool as batchRenameTool } from "../tools/batch-rename";
import { officeToPdfTool, pdfToWordTool } from "../tools/docs-convert";
import { tool as fileHashTool } from "../tools/file-hash";
import { tool as imageBase64Tool } from "../tools/image-base64";
import { tool as imageCompressTool } from "../tools/image-compress";
import { tool as imageConvertTool } from "../tools/image-convert";
import { tool as imageCropTool } from "../tools/image-crop";
import { tool as imageFaviconTool } from "../tools/image-favicon";
import { tool as imageMetadataTool } from "../tools/image-metadata";
import { tool as imageWatermarkTool } from "../tools/image-watermark";
import { tool as pdfEssentialsTool } from "../tools/pdf-essentials";
import { tool as pdfAdvancedTool } from "../tools/pdf-advanced";
import { tool as videoCompressTool } from "../tools/video-compress";
import { tool as videoConvertTool } from "../tools/video-convert";
import { tool as videoFramesTool } from "../tools/video-frames";
import { tool as videoGifTool } from "../tools/video-gif";
import { tool as videoMetadataTool } from "../tools/video-metadata";
import { tool as videoTrimTool } from "../tools/video-trim";

export const TOOLS: ToolDefinition[] = [
  fileHashTool,
  imageConvertTool,
  imageCompressTool,
  imageCropTool,
  imageWatermarkTool,
  imageMetadataTool,
  imageFaviconTool,
  imageBase64Tool,
  audioConvertTool,
  audioCompressTool,
  audioTrimTool,
  audioMetadataTool,
  audioExtractTool,
  videoConvertTool,
  videoCompressTool,
  videoTrimTool,
  videoGifTool,
  videoFramesTool,
  videoMetadataTool,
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
