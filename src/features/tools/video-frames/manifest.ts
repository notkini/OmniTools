import { Images } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoFramesPage from "./VideoFrames";

export const tool: ToolDefinition = {
  id: "video-frames",
  name: "Frame Extraction",
  description:
    "Extract PNG or JPEG frames at intervals or exact timestamps with FFmpeg",
  category: "files",
  icon: Images,
  keywords: [
    "video",
    "frames",
    "screenshot",
    "timestamps",
    "interval",
    "png",
    "jpeg",
    "ffmpeg",
  ],
  routePath: "/tools/video-frames",
  load: async () => ({ default: VideoFramesPage }),
};
