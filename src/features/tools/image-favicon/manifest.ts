import { Star } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageFaviconPage from "./ImageFavicon";

export const tool: ToolDefinition = {
  id: "image-favicon",
  name: "Favicon Generator",
  description: "Turn one image into a multi-size ICO favicon locally",
  category: "files",
  icon: Star,
  keywords: ["favicon", "icon", "ico", "website", "browser", "image"],
  routePath: "/tools/image-favicon",
  load: async () => ({ default: ImageFaviconPage }),
};
