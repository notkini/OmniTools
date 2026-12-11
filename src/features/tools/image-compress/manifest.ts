import { Minimize2 } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageCompressPage from "./ImageCompress";

export const tool: ToolDefinition = {
  id: "image-compress",
  name: "Image Compress",
  description: "Shrink PNG, JPEG and WebP images locally without uploading them",
  category: "files",
  icon: Minimize2,
  keywords: ["compress", "optimize", "shrink", "image", "png", "jpeg", "webp", "quality"],
  routePath: "/tools/image-compress",
  load: async () => ({ default: ImageCompressPage }),
};
