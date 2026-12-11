import { AudioLines } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import AudioConvertPage from "./AudioConvert";

export const tool: ToolDefinition = {
  id: "audio-convert",
  name: "Audio Converter",
  description:
    "Convert MP3, WAV, OGG, FLAC, M4A and more locally with your installed FFmpeg",
  category: "files",
  icon: AudioLines,
  keywords: [
    "audio",
    "convert",
    "mp3",
    "wav",
    "ogg",
    "flac",
    "m4a",
    "aac",
    "wma",
    "aiff",
    "ffmpeg",
  ],
  routePath: "/tools/audio-convert",
  load: async () => ({ default: AudioConvertPage }),
};
