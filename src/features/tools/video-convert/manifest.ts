import { Film } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoConvertPage from "./VideoConvert";

export const tool: ToolDefinition = {
  id: "video-convert",
  name: "Video Converter",
  description:
    "Convert MP4, MKV, MOV, AVI and WebM videos locally with your installed FFmpeg",
  category: "files",
  icon: Film,
  keywords: [
    "video",
    "convert",
    "mp4",
    "mkv",
    "mov",
    "avi",
    "webm",
    "h264",
    "vp9",
    "ffmpeg",
  ],
  routePath: "/tools/video-convert",
  load: async () => ({ default: VideoConvertPage }),
};
