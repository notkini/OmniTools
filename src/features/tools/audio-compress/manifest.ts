import { Minimize2 } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import AudioCompressPage from "./AudioCompress";

export const tool: ToolDefinition = {
  id: "audio-compress",
  name: "Audio Compress",
  description:
    "Shrink MP3, OGG, M4A and other audio with a lower bitrate and optional sample rate",
  category: "files",
  icon: Minimize2,
  keywords: [
    "audio",
    "compress",
    "bitrate",
    "sample rate",
    "shrink",
    "mp3",
    "ogg",
    "m4a",
    "flac",
    "wav",
    "ffmpeg",
  ],
  routePath: "/tools/audio-compress",
  load: async () => ({ default: AudioCompressPage }),
};
