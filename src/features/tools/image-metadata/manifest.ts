import { Info } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageMetadataPage from "./ImageMetadata";

export const tool: ToolDefinition = {
  id: "image-metadata",
  name: "Metadata Inspector",
  description: "Read EXIF and XMP metadata locally, then export copies with it removed",
  category: "files",
  icon: Info,
  keywords: ["metadata", "exif", "xmp", "gps", "privacy", "strip", "remove", "image"],
  routePath: "/tools/image-metadata",
  load: async () => ({ default: ImageMetadataPage }),
};
