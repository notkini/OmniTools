import { Clapperboard } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import AudioExtractPage from "./AudioExtract";

export const tool: ToolDefinition = {
  id: "audio-extract",
  name: "Audio Extraction",
  description:
    "Extract the first audio track from MP4, MKV, MOV, WebM and other videos locally",
  category: "files",
  icon: Clapperboard,
  keywords: [
    "audio",
    "extract",
    "video",
    "mp4",
    "mkv",
    "mov",
    "webm",
    "soundtrack",
    "mp3",
    "wav",
    "ffmpeg",
  ],
  routePath: "/tools/audio-extract",
  load: async () => ({ default: AudioExtractPage }),
};
