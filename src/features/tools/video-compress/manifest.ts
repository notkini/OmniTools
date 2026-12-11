import { Minimize2 } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoCompressPage from "./VideoCompress";

export const tool: ToolDefinition = {
  id: "video-compress",
  name: "Video Compressor",
  description:
    "Shrink MP4, MKV, MOV, AVI and WebM videos with real FFmpeg re-encoding",
  category: "files",
  icon: Minimize2,
  keywords: [
    "video",
    "compress",
    "shrink",
    "smaller",
    "bitrate",
    "resolution",
    "ffmpeg",
  ],
  routePath: "/tools/video-compress",
  load: async () => ({ default: VideoCompressPage }),
};
