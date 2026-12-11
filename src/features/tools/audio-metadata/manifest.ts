import { Tags } from "lucide-react";
import type { ToolDefinition } from "../../tool-registry/types";
import AudioMetadataPage from "./AudioMetadata";

export const tool: ToolDefinition = {
  id: "audio-metadata",
  name: "Audio Metadata",
  description:
    "Inspect and write ID3/Vorbis tags such as title, artist, album and year locally",
  category: "files",
  icon: Tags,
  keywords: [
    "audio",
    "metadata",
    "tags",
    "id3",
    "vorbis",
    "title",
    "artist",
    "album",
    "year",
    "genre",
    "mp3",
    "flac",
    "ogg",
    "m4a",
  ],
  routePath: "/tools/audio-metadata",
  load: async () => ({ default: AudioMetadataPage }),
};
