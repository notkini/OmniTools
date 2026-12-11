import { Scissors } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import AudioTrimPage from "./AudioTrim";

export const tool: ToolDefinition = {
  id: "audio-trim",
  name: "Audio Trim",
  description:
    "Cut a precise start and end range from audio files while keeping their original container",
  category: "files",
  icon: Scissors,
  keywords: ["audio", "trim", "cut", "crop", "start", "end", "mp3", "wav", "flac", "ffmpeg"],
  routePath: "/tools/audio-trim",
  load: async () => ({ default: AudioTrimPage }),
};
