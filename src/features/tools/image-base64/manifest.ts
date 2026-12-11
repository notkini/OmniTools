import { Binary } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import ImageBase64Page from "./ImageBase64";

export const tool: ToolDefinition = {
  id: "image-base64",
  name: "Base64 Conversion",
  description: "Encode images as Base64 data URIs or restore images from Base64 text",
  category: "files",
  icon: Binary,
  keywords: ["base64", "data uri", "encode", "decode", "embed", "image"],
  routePath: "/tools/image-base64",
  load: async () => ({ default: ImageBase64Page }),
};
