import { describe, expect, it } from "vitest";
import type { ErrorCode } from "./api";
import { MASCOT_URLS } from "./parts/Mascot";
import {
  TALK,
  copyingWords,
  errorWords,
  formatBytes,
  formatCount,
  formatProgressCount,
  formatTimeLeft,
  formatWhen,
  friendlyReason,
  kindName,
  percent,
  placeName,
  talkLines,
  type ErrorPlace,
  type Stage,
} from "./words";

describe("formatBytes", () => {
  it("formats decimal sizes like Finder without rounding to 1000", () => {
    expect(formatBytes(0)).toBe("0 bytes");
    expect(formatBytes(-5)).toBe("0 bytes");
    expect(formatBytes(1)).toBe("1 byte");
    expect(formatBytes(2)).toBe("2 bytes");
    expect(formatBytes(512)).toBe("512 bytes");
    expect(formatBytes(999)).toBe("999 bytes");
    expect(formatBytes(1000)).toBe("1 KB");
    expect(formatBytes(1_200_000)).toBe("1.2 MB");
    expect(formatBytes(38_400_000_000)).toBe("38.4 GB");
    expect(formatBytes(99_400_000)).toBe("99.4 MB");
    expect(formatBytes(99_950_000)).toBe("100 MB");
    expect(formatBytes(125_400_000)).toBe("125 MB");
    expect(formatBytes(999_500_000)).toBe("1 GB");
    expect(formatBytes(999_999_999)).toBe("1 GB");
  });
});

describe("formatCount", () => {
  it("uses singular for 1 and English thousands separators", () => {
    expect(formatCount(0, "photo", "photos")).toBe("0 photos");
    expect(formatCount(1, "photo", "photos")).toBe("1 photo");
    expect(formatCount(2431, "photo", "photos")).toBe("2,431 photos");
  });
});

describe("formatProgressCount", () => {
  it("formats done of total using singular only when total is 1", () => {
    expect(formatProgressCount(41000, 58387, "file", "files")).toBe(
      "41,000 of 58,387 files",
    );
    expect(formatProgressCount(1, 1, "file", "files")).toBe("1 of 1 file");
    expect(formatProgressCount(1, 2, "file", "files")).toBe("1 of 2 files");
  });
});

describe("friendlyReason", () => {
  it("rewrites Permission denied, capitalizes other reasons, and handles empty strings", () => {
    expect(friendlyReason("Permission denied")).toBe(
      "Android would not let Moota read it",
    );
    expect(friendlyReason("it kept changing while it was being copied")).toBe(
      "It kept changing while it was being copied",
    );
    expect(friendlyReason("Permission denied on SD card")).toBe(
      "Permission denied on SD card",
    );
    expect(friendlyReason("Connection lost")).toBe("Connection lost");
    expect(friendlyReason("")).toBe("");
  });
});

describe("formatTimeLeft", () => {
  it("rounds up to whole minutes with exact singulars", () => {
    expect(formatTimeLeft(null)).toBe("Working out the time left");
    expect(formatTimeLeft(0)).toBe("Less than a minute left");
    expect(formatTimeLeft(59)).toBe("Less than a minute left");
    expect(formatTimeLeft(60)).toBe("About 1 minute left");
    expect(formatTimeLeft(61)).toBe("About 2 minutes left");
    expect(formatTimeLeft(12 * 60)).toBe("About 12 minutes left");
    expect(formatTimeLeft(3599)).toBe("About 1 hour left");
    expect(formatTimeLeft(3600)).toBe("About 1 hour left");
    expect(formatTimeLeft(3601)).toBe("About 1 hour 1 minute left");
    expect(formatTimeLeft(3600 + 5 * 60)).toBe("About 1 hour 5 minutes left");
    expect(formatTimeLeft(2 * 3600 + 2 * 60)).toBe(
      "About 2 hours 2 minutes left",
    );
  });
});

describe("percent", () => {
  it("rounds down and reaches 100 only when done >= total", () => {
    expect(percent(0, 0)).toBe(0);
    expect(percent(10, 0)).toBe(0);
    expect(percent(0, 100)).toBe(0);
    expect(percent(50, 100)).toBe(50);
    expect(percent(999, 1000)).toBe(99);
    expect(percent(1000, 1000)).toBe(100);
    expect(percent(1200, 1000)).toBe(100);
  });
});

describe("kind wording", () => {
  it("names kinds and copying text without ellipsis", () => {
    expect(kindName("photos")).toBe("Photos");
    expect(kindName("videos")).toBe("Videos");
    expect(kindName("music")).toBe("Music");
    expect(kindName("documents")).toBe("Documents");
    expect(kindName("chats")).toBe("Chats");
    expect(kindName("other")).toBe("Other files");

    expect(copyingWords("photos")).toBe("Copying photos");
    expect(copyingWords("videos")).toBe("Copying videos");
    expect(copyingWords("music")).toBe("Copying songs");
    expect(copyingWords("documents")).toBe("Copying documents");
    expect(copyingWords("chats")).toBe("Copying chats and voice notes");
    expect(copyingWords("other")).toBe("Copying other files");
    for (const kind of [
      "photos",
      "videos",
      "music",
      "documents",
      "chats",
      "other",
    ] as const) {
      expect(copyingWords(kind).endsWith("...")).toBe(false);
      expect(copyingWords(kind).endsWith("…")).toBe(false);
    }
  });
});

describe("formatWhen", () => {
  it("treats BackupRecord timestamps as Unix seconds", () => {
    const formatted = formatWhen(1_700_000_000, "en-US", "UTC");
    expect(formatted).toContain("2023");
    expect(formatted).toContain("Nov");
    expect(formatted).toContain("14");
  });
});

describe("placeName", () => {
  it("extracts paths from find permission denied lines and keeps other lines unchanged", () => {
    expect(
      placeName("find: /storage/emulated/0/Android/data: Permission denied"),
    ).toBe("/storage/emulated/0/Android/data");
    expect(
      placeName("find: /storage/emulated/0/Notes: 2024: Permission denied"),
    ).toBe("/storage/emulated/0/Notes: 2024");
    expect(
      placeName("find: '/storage/emulated/0/Android/obb': Permission denied"),
    ).toBe("/storage/emulated/0/Android/obb");
    expect(
      placeName('find: "/storage/emulated/0/Android/obb": Permission denied'),
    ).toBe("/storage/emulated/0/Android/obb");
    expect(
      placeName(
        "find: \u2018/storage/emulated/0/Notes: old\u2019: Permission denied",
      ),
    ).toBe("/storage/emulated/0/Notes: old");
    expect(
      placeName(
        "find: \u201C/storage/emulated/0/Notes: old\u201D: Permission denied",
      ),
    ).toBe("/storage/emulated/0/Notes: old");
    expect(placeName("find: '': Permission denied")).toBe(
      "find: '': Permission denied",
    );
    expect(placeName("find: /storage/emulated/0/bad: I/O error")).toBe(
      "find: /storage/emulated/0/bad: I/O error",
    );
    expect(placeName("SD card (/storage/1234-5678): I/O error")).toBe(
      "SD card (/storage/1234-5678): I/O error",
    );
  });
});

describe("TALK and talkLines", () => {
  it("gives every stage a pose and at least one non-empty line, and finished lines hold no braces", () => {
    const stages = Object.keys(TALK) as Stage[];
    expect(stages.length).toBe(29);
    for (const stage of stages) {
      const entry = TALK[stage];
      if (stage === "pausing") {
        expect(entry.pose).toBe("keep");
      } else {
        expect(entry.pose === "keep").toBe(false);
        expect(entry.pose in MASCOT_URLS).toBe(true);
      }
      expect(entry.lines.length).toBeGreaterThanOrEqual(1);
      for (const line of entry.lines) {
        expect(line.trim().length).toBeGreaterThan(0);
      }
      const finished = talkLines(stage, { model: "Pixel 8", files: 12_480 });
      for (const line of finished) {
        expect(line).not.toMatch(/[{}]/);
      }
    }
  });

  it("formats connected model safely including null and $&, and ready file counts", () => {
    expect(talkLines("connected", { model: null, files: 0 })).toEqual([
      "Yay, I found your phone!",
    ]);
    expect(talkLines("connected", { model: "Pixel $& 8", files: 0 })).toEqual([
      "Yay, I found your Pixel $& 8!",
    ]);
    expect(talkLines("ready", { model: "Pixel 8", files: 0 })).toEqual([
      "I found 0 files. Shall I pack them up?",
    ]);
    expect(talkLines("ready", { model: "Pixel 8", files: 1 })).toEqual([
      "I found 1 file. Shall I pack it up?",
    ]);
    expect(talkLines("ready", { model: "Pixel 8", files: 12_480 })).toEqual([
      "I found 12,480 files. Shall I pack them up?",
    ]);
  });
});

describe("errorWords", () => {
  it("maps failed errors by place keeping technical details untouched, and passes other codes through", () => {
    const tech = "exit status 126: find: exec stat: Argument list too long";
    const expectedByPlace: Record<ErrorPlace, string> = {
      status: "Moota could not check for your phone.",
      download:
        "The tool from Google could not be downloaded. Check your internet connection and try again.",
      scan: "Moota could not finish looking through your phone.",
      ready: "That folder could not be used. Choose another one or try again.",
      backup: "The backup could not carry on.",
    };
    const places: ErrorPlace[] = [
      "status",
      "download",
      "scan",
      "ready",
      "backup",
    ];
    for (const place of places) {
      expect(errorWords({ code: "failed", message: tech }, place)).toEqual({
        sentence: expectedByPlace[place],
        details: tech,
      });
      expect(errorWords({ code: "failed", message: "   " }, place)).toEqual({
        sentence: expectedByPlace[place],
        details: null,
      });
    }

    const ownCodes: ErrorCode[] = ["busy", "stopped", "unplugged", "badInput"];
    for (const code of ownCodes) {
      for (const place of places) {
        expect(
          errorWords({ code, message: "Plain message." }, place),
        ).toEqual({
          sentence: "Plain message.",
          details: null,
        });
      }
    }
  });
});
