import type { AppError, Kind } from "./api";
import type { MascotPose } from "./parts/Mascot";

export type Stage =
  | "starting"
  | "toolNeeded"
  | "fetchingTool"
  | "noPhone"
  | "allow"
  | "offline"
  | "several"
  | "connected"
  | "connectProblem"
  | "scanProblem"
  | "looking"
  | "ready"
  | "nothingFound"
  | "workingOut"
  | "photos"
  | "videos"
  | "music"
  | "documents"
  | "savingMessages"
  | "savingContacts"
  | "savingCalls"
  | "savingCalendar"
  | "chats"
  | "other"
  | "pausing"
  | "paused"
  | "unplugged"
  | "allowAgain"
  | "allPacked"
  | "someLeft"
  | "nothingNew"
  | "notFinished"
  | "backupProblem";

export interface TalkEntry {
  pose: MascotPose | "keep";
  lines: readonly [string, ...string[]];
}

export interface TalkDetails {
  model: string | null;
  files: number;
}

export type ErrorPlace = "status" | "download" | "scan" | "ready" | "backup";

export const TALK: Record<Stage, TalkEntry> = {
  starting: {
    pose: "waiting",
    lines: ["Hello! I'm Moota. Let me look for your phone."],
  },
  toolNeeded: {
    pose: "asking",
    lines: [
      "To talk to your phone, I need a small tool from Google. Shall I fetch it?",
    ],
  },
  fetchingTool: {
    pose: "looking",
    lines: [
      "I'm fetching a small tool from Google, so I can talk to your phone.",
    ],
  },
  noPhone: {
    pose: "waiting",
    lines: [
      "Hello! I'm Moota. Plug in your phone and I'll pack its files.",
      "Got the cable? These steps help your phone say hello to me.",
    ],
  },
  allow: {
    pose: "asking",
    lines: [
      "Your phone is asking about me. Tap Allow and I can start looking.",
    ],
  },
  offline: {
    pose: "unplugged",
    lines: ["I can almost hear your phone. Could you plug it in again?"],
  },
  several: {
    pose: "ready",
    lines: ["So many phones! Which one shall I pack?"],
  },
  connected: {
    pose: "connected",
    lines: ["Yay, I found your {model}!"],
  },
  connectProblem: {
    pose: "oops",
    lines: ["Something got in my way. Shall we try again?"],
  },
  scanProblem: {
    pose: "oops",
    lines: [
      "I got stuck while looking through your phone. Shall we try again?",
    ],
  },
  looking: {
    pose: "looking",
    lines: [
      "I'm looking in every folder I can open.",
      "Lots to see here. A full phone can take a few minutes.",
      "I'm only looking. Nothing on your phone changes.",
    ],
  },
  ready: {
    pose: "ready",
    lines: ["I found {files} files. Shall I pack them up?"],
  },
  nothingFound: {
    pose: "oops",
    lines: ["I looked, but I found no files to pack."],
  },
  workingOut: {
    pose: "looking",
    lines: ["Let me check what I've packed before."],
  },
  photos: {
    pose: "photos",
    lines: [
      "Say cheese! Your photos are coming with me.",
      "I check every file after I copy it.",
    ],
  },
  videos: {
    pose: "videos",
    lines: [
      "Lights, camera, packing!",
      "Videos are heavy, so this part can take longer.",
    ],
  },
  music: {
    pose: "music",
    lines: ["I'm humming along while I pack your songs."],
  },
  documents: {
    pose: "documents",
    lines: ["Glasses on. I'm packing your documents."],
  },
  savingMessages: { pose: "documents", lines: ["I'm saving your messages.", "Your messages are going into the backup."] },
  savingContacts: { pose: "documents", lines: ["I'm saving your contacts.", "Your contacts are coming with me."] },
  savingCalls: { pose: "documents", lines: ["I'm saving your call history.", "Your recent calls are coming with me."] },
  savingCalendar: { pose: "documents", lines: ["I'm saving your calendar.", "Your events are coming with me."] },
  chats: {
    pose: "chats",
    lines: ["I'm packing chat photos and voice notes."],
  },
  other: {
    pose: "other",
    lines: ["Odds and ends come too."],
  },
  pausing: {
    pose: "keep",
    lines: ["Just finishing what's in my hands."],
  },
  paused: {
    pose: "paused",
    lines: ["A little nap. Wake me when you want to carry on."],
  },
  unplugged: {
    pose: "unplugged",
    lines: [
      "Oops, the cable came out. Plug it in and I'll carry on from here.",
    ],
  },
  allowAgain: {
    pose: "asking",
    lines: [
      "Your phone is asking about me again. Tap Allow and I'll carry on.",
    ],
  },
  allPacked: {
    pose: "done",
    lines: ["All packed! I copied and checked every file I found."],
  },
  someLeft: {
    pose: "ready",
    lines: [
      "Packing is done, but some things stayed behind. Have a look below.",
    ],
  },
  nothingNew: {
    pose: "done",
    lines: ["Nothing new to pack. Your backup is up to date."],
  },
  notFinished: {
    pose: "oops",
    lines: [
      "I didn't get to the end. Start again and I'll skip what I already have.",
    ],
  },
  backupProblem: {
    pose: "oops",
    lines: ["Something stopped me. Try again and I'll carry on from there."],
  },
};

const BYTE_UNITS = ["KB", "MB", "GB", "TB", "PB"] as const;
const NUMBER_FORMAT = new Intl.NumberFormat("en");

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 bytes";
  }
  if (bytes < 1000) {
    const whole = Math.floor(bytes);
    return `${whole} ${whole === 1 ? "byte" : "bytes"}`;
  }
  let value = bytes / 1000;
  let unitIndex = 0;
  while (unitIndex < BYTE_UNITS.length - 1) {
    const rounded = value < 100 ? Math.round(value * 10) / 10 : Math.round(value);
    if (rounded < 1000) {
      break;
    }
    value /= 1000;
    unitIndex += 1;
  }
  const unit = BYTE_UNITS[unitIndex];
  if (value < 100) {
    const rounded = Math.round(value * 10) / 10;
    const text = Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
    return `${text} ${unit}`;
  }
  return `${Math.round(value)} ${unit}`;
}

export function formatCount(n: number, one: string, many: string): string {
  const label = n === 1 ? one : many;
  return `${NUMBER_FORMAT.format(n)} ${label}`;
}

export function formatProgressCount(
  done: number,
  total: number,
  one: string,
  many: string,
): string {
  const label = total === 1 ? one : many;
  return `${NUMBER_FORMAT.format(done)} of ${NUMBER_FORMAT.format(total)} ${label}`;
}

export function friendlyReason(reason: string): string {
  if (reason === "Permission denied") {
    return "Android would not let Moota read it";
  }
  const first = reason.charAt(0);
  if (first.length === 0) {
    return "";
  }
  return first.toUpperCase() + reason.slice(1);
}

export function formatTimeLeft(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds < 0) {
    return "Working out the time left";
  }
  if (seconds < 60) {
    return "Less than a minute left";
  }
  const totalMinutes = Math.ceil(seconds / 60);
  if (totalMinutes < 60) {
    return `About ${totalMinutes} ${totalMinutes === 1 ? "minute" : "minutes"} left`;
  }
  const hours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  const hourWord = hours === 1 ? "hour" : "hours";
  if (minutes === 0) {
    return `About ${hours} ${hourWord} left`;
  }
  const minuteWord = minutes === 1 ? "minute" : "minutes";
  return `About ${hours} ${hourWord} ${minutes} ${minuteWord} left`;
}

export function percent(done: number, total: number): number {
  if (!Number.isFinite(total) || total <= 0) {
    return 0;
  }
  if (!Number.isFinite(done) || done <= 0) {
    return 0;
  }
  if (done >= total) {
    return 100;
  }
  return Math.min(99, Math.floor((done / total) * 100));
}

export function kindName(kind: Kind): string {
  switch (kind) {
    case "photos":
      return "Photos";
    case "videos":
      return "Videos";
    case "music":
      return "Music";
    case "documents":
      return "Documents";
    case "chats":
      return "Chats";
    case "other":
      return "Other files";
  }
}

export function copyingWords(kind: Kind): string {
  switch (kind) {
    case "photos":
      return "Copying photos";
    case "videos":
      return "Copying videos";
    case "music":
      return "Copying songs";
    case "documents":
      return "Copying documents";
    case "chats":
      return "Copying chats and voice notes";
    case "other":
      return "Copying other files";
  }
}

export function personalCopyingWords(kind: "messages" | "contacts" | "calls" | "calendar"): string {
  switch (kind) {
    case "messages": return "Saving your messages";
    case "contacts": return "Saving your contacts";
    case "calls": return "Saving your call history";
    case "calendar": return "Saving your calendar";
  }
}

/** BackupRecord times from the engine are Unix seconds. */
export function formatWhen(
  epochSeconds: number,
  locale?: string,
  timeZone?: string,
): string {
  const options: Intl.DateTimeFormatOptions = {
    dateStyle: "medium",
    timeStyle: "short",
    ...(timeZone !== undefined ? { timeZone } : {}),
  };
  return new Intl.DateTimeFormat(locale, options).format(
    new Date(epochSeconds * 1000),
  );
}

const FIND_PERMISSION_DENIED = /^find: (.+): Permission denied$/;

function stripMatchingQuotes(text: string): string {
  if (text.length >= 2) {
    const first = text[0];
    const last = text[text.length - 1];
    const matched =
      (first === "'" && last === "'") ||
      (first === '"' && last === '"') ||
      (first === "\u2018" && last === "\u2019") ||
      (first === "\u201C" && last === "\u201D");
    if (matched) {
      return text.slice(1, -1);
    }
  }
  return text;
}

/**
 * Extracts the path from a `find: PATH: Permission denied` line (with optional
 * straight or curly quotes around PATH). Returns any other line unchanged so
 * unexpected reasons are never hidden.
 */
export function placeName(line: string): string {
  const match = FIND_PERMISSION_DENIED.exec(line);
  if (match === null) {
    return line;
  }
  const raw = match[1];
  if (raw === undefined) {
    return line;
  }
  const unquoted = stripMatchingQuotes(raw);
  return unquoted.length > 0 ? unquoted : line;
}

export function talkLines(
  stage: Stage,
  details: TalkDetails,
): readonly [string, ...string[]] {
  if (stage === "connected") {
    const model = details.model;
    if (model === null || model.trim() === "") {
      return ["Yay, I found your phone!"];
    }
    // Function replacement keeps literal sequences like "$&" intact.
    return [TALK.connected.lines[0].replace("{model}", () => model)];
  }
  if (stage === "ready") {
    if (details.files === 1) {
      return ["I found 1 file. Shall I pack it up?"];
    }
    return [
      TALK.ready.lines[0].replace("{files}", () =>
        NUMBER_FORMAT.format(details.files),
      ),
    ];
  }
  return TALK[stage].lines;
}

const FAILED_SENTENCES: Record<ErrorPlace, string> = {
  status: "Moota could not check for your phone.",
  download:
    "The tool from Google could not be downloaded. Check your internet connection and try again.",
  scan: "Moota could not finish looking through your phone.",
  ready: "That folder could not be used. Choose another one or try again.",
  backup: "The backup could not carry on.",
};

export function errorWords(
  error: AppError,
  during: ErrorPlace,
): { sentence: string; details: string | null } {
  if (error.code === "failed") {
    return {
      sentence: FAILED_SENTENCES[during],
      details: error.message.trim().length > 0 ? error.message : null,
    };
  }
  return {
    sentence: error.message,
    details: null,
  };
}
