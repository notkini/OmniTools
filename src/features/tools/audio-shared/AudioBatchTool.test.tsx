import { describe, expect, it } from "vitest";
import {
  AUDIO_EXTENSIONS,
  AUDIO_OUTPUT_FORMATS,
  formatDuration,
  isLossyFormat,
  parseAudioEngineInfo,
  VIDEO_EXTENSIONS,
} from "./index";

describe("audio-shared helpers", () => {
  it("formats real seconds without inventing precision", () => {
    expect(formatDuration(0)).toBe("0:00");
    expect(formatDuration(5.4)).toBe("0:05");
    expect(formatDuration(65.4)).toBe("1:05");
    expect(formatDuration(3661)).toBe("1:01:01");
    expect(formatDuration(Number.NaN)).toBe("0:00");
  });

  it("parses a real engine response and keeps both executables", () => {
    const parsed = parseAudioEngineInfo({
      available: true,
      ffmpegPath: "C:\\ffmpeg\\bin\\ffmpeg.exe",
      ffprobePath: "C:\\ffmpeg\\bin\\ffprobe.exe",
      version: "ffmpeg version 9.0.1",
    });
    expect(parsed.available).toBe(true);
    expect(parsed.ffmpegPath).toBe("C:\\ffmpeg\\bin\\ffmpeg.exe");
    expect(parsed.ffprobePath).toBe("C:\\ffmpeg\\bin\\ffprobe.exe");
    expect(parsed.version).toBe("ffmpeg version 9.0.1");
  });

  it("turns a missing or unexpected engine response into an honest banner", () => {
    expect(parseAudioEngineInfo(null)).toEqual({
      available: false,
      message: "The FFmpeg check returned an unexpected response.",
    });
    expect(
      parseAudioEngineInfo({
        available: false,
        message: "FFmpeg was not found.",
      }),
    ).toEqual({ available: false, message: "FFmpeg was not found." });
  });

  it("keeps the format matrix honest about lossy and lossless output", () => {
    expect(isLossyFormat("mp3")).toBe(true);
    expect(isLossyFormat("m4a")).toBe(true);
    expect(isLossyFormat("ogg")).toBe(true);
    expect(isLossyFormat("wav")).toBe(false);
    expect(isLossyFormat("flac")).toBe(false);
    expect(AUDIO_OUTPUT_FORMATS.map((entry) => entry.value)).toEqual([
      "mp3",
      "m4a",
      "ogg",
      "wav",
      "flac",
    ]);
  });

  it("accepts the documented audio inputs and keeps video separate", () => {
    for (const extension of ["mp3", "wav", "ogg", "flac", "m4a", "aac", "wma"]) {
      expect(AUDIO_EXTENSIONS.has(extension)).toBe(true);
      expect(VIDEO_EXTENSIONS.has(extension)).toBe(false);
    }
    for (const extension of ["mp4", "mkv", "mov", "webm"]) {
      expect(VIDEO_EXTENSIONS.has(extension)).toBe(true);
      expect(AUDIO_EXTENSIONS.has(extension)).toBe(false);
    }
  });
});
