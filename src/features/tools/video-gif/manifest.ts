import { Clapperboard } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoGifPage from "./VideoGif";

export const tool: ToolDefinition = {
  id: "video-gif",
  name: "Video to GIF",
  description:
    "Turn a video range into an animated GIF with a real FFmpeg palette",
  category: "files",
  icon: Clapperboard,
  keywords: ["video", "gif", "animate", "loop", "palette", "ffmpeg"],
  routePath: "/tools/video-gif",
  load: async () => ({ default: VideoGifPage }),
};
