import { Scissors } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoTrimPage from "./VideoTrim";

export const tool: ToolDefinition = {
  id: "video-trim",
  name: "Video Trimmer",
  description:
    "Cut frame-accurate clips from videos locally with your installed FFmpeg",
  category: "files",
  icon: Scissors,
  keywords: ["video", "trim", "cut", "clip", "range", "ffmpeg"],
  routePath: "/tools/video-trim",
  load: async () => ({ default: VideoTrimPage }),
};
