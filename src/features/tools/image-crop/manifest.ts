import { Crop } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageCropPage from "./ImageCrop";

export const tool: ToolDefinition = {
  id: "image-crop",
  name: "Image Crop",
  description: "Crop images to a free rectangle or a fixed aspect ratio with a live preview",
  category: "files",
  icon: Crop,
  keywords: ["crop", "trim", "aspect", "ratio", "square", "image"],
  routePath: "/tools/image-crop",
  load: async () => ({ default: ImageCropPage }),
};
