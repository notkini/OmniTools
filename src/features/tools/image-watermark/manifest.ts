import { Type } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageWatermarkPage from "./ImageWatermark";

export const tool: ToolDefinition = {
  id: "image-watermark",
  name: "Image Watermark",
  description: "Overlay text or an image stamp on photos, with opacity and nine anchor positions",
  category: "files",
  icon: Type,
  keywords: ["watermark", "overlay", "stamp", "text", "logo", "opacity", "image"],
  routePath: "/tools/image-watermark",
  load: async () => ({ default: ImageWatermarkPage }),
};
