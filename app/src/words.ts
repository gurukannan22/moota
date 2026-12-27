import type { Kind } from "./api";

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
