import { FileVideo } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import VideoMetadataPage from "./VideoMetadata";

export const tool: ToolDefinition = {
  id: "video-metadata",
  name: "Video Metadata",
  description:
    "Read codecs, resolution, duration, streams and embedded tags with ffprobe",
  category: "files",
  icon: FileVideo,
  keywords: [
    "video",
    "metadata",
    "codec",
    "resolution",
    "duration",
    "streams",
    "ffprobe",
  ],
  routePath: "/tools/video-metadata",
  load: async () => ({ default: VideoMetadataPage }),
};
