import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export type Kind =
  | "photos"
  | "videos"
  | "music"
  | "documents"
  | "chats"
  | "other";

export type PersonalKind = "messages" | "contacts" | "calls" | "calendar";

export interface PersonalResult {
  kind: PersonalKind;
  saved: number | null;
  attachments: number;
  refused: string | null;
  problems: string[];
}

export interface PersonalProgress {
  kind: PersonalKind;
  done?: number;
  total?: number;
}

export type ErrorCode =
  | "busy"
  | "stopped"
  | "unplugged"
  | "badInput"
  | "failed";

export interface AppError {
  code: ErrorCode;
  message: string;
}

export interface PhoneInfo {
  serial: string;
  model: string | null;
}

export interface ListedPhone {
  serial: string;
  model: string | null;
  ready: boolean;
}

export type PhoneStatus =
  | { state: "noTool" }
  | { state: "noPhone" }
  | { state: "unauthorized" }
  | { state: "offline" }
  | { state: "ready"; phone: PhoneInfo }
  | { state: "several"; phones: ListedPhone[] };

export interface KindTotal {
  kind: Kind;
  files: number;
  bytes: number;
}

export interface Problem {
  path: string;
  reason: string;
}

export interface BackupRecord {
  started: number;
  ended: number | null;
  finished: boolean;
  problems: number;
}

export interface Destination {
  folder: string;
  freeBytes: number;
  lastBackup: BackupRecord | null;
}

export interface ScanResult {
  phone: PhoneInfo;
  kinds: KindTotal[];
  files: number;
  bytes: number;
  refused: string[];
  skipped: string[];
}

export interface BackupReport {
  finished: boolean;
  found: number;
  copied: number;
  copiedBytes: number;
  alreadyHad: number;
  kinds: Kind[];
  leftOut: KindTotal[];
  failed: Problem[];
  refused: string[];
  skipped: string[];
  personal: PersonalResult[];
  personalLeftOut: PersonalKind[];
  folder: string;
}

export interface Progress {
  kind: Kind;
  doneFiles: number;
  totalFiles: number;
  doneBytes: number;
  totalBytes: number;
  secondsLeft: number | null;
  personal?: PersonalProgress;
}

export interface ToolProgress {
  doneBytes: number;
  totalBytes: number | null;
}

export interface DuplicateCopy {
  id: string;
  local: string;
  modified: number;
  kind: Kind;
}

export interface DuplicateGroup {
  id: string;
  size: number;
  keep: string;
  copies: DuplicateCopy[];
}

export interface DuplicatesFound {
  groups: DuplicateGroup[];
  freeableBytes: number;
  changedFiles: number;
}

export interface DuplicateChoice {
  groupId: string;
  keep: string;
  remove: string[];
}

export interface DuplicateSkipped {
  id: string;
  reason: string;
}

export interface DuplicatesRemoved {
  count: number;
  bytesFreed: number;
  stopped: boolean;
  skipped: DuplicateSkipped[];
}

export interface DuplicatesProgress {
  done: number;
  total: number;
}

export type UnlistenFn = () => void;

export interface Api {
  phoneStatus: () => Promise<PhoneStatus>;
  downloadTool: () => Promise<void>;
  scanPhone: (serial: string) => Promise<ScanResult>;
  startBackup: (
    serial: string,
    folder: string,
    choices: { kinds: Kind[]; personal: PersonalKind[] },
  ) => Promise<BackupReport>;
  stopJob: () => Promise<void>;
  suggestFolder: (serial: string, model: string | null) => Promise<Destination>;
  chooseFolder: () => Promise<string | null>;
  checkFolder: (folder: string) => Promise<Destination>;
  openBackupFolder: () => Promise<void>;
  stopAndClose: () => Promise<void>;
  findDuplicates: (folder: string) => Promise<DuplicatesFound>;
  removeDuplicates: (
    folder: string,
    choices: DuplicateChoice[],
  ) => Promise<DuplicatesRemoved>;
  onProgress: (handler: (progress: Progress) => void) => Promise<UnlistenFn>;
  onToolProgress: (
    handler: (progress: ToolProgress) => void,
  ) => Promise<UnlistenFn>;
  onDuplicatesProgress: (
    handler: (progress: DuplicatesProgress) => void,
  ) => Promise<UnlistenFn>;
  onCloseAsked: (handler: () => void) => Promise<UnlistenFn>;
}

const ERROR_CODES: readonly ErrorCode[] = [
  "busy",
  "stopped",
  "unplugged",
  "badInput",
  "failed",
];

function isErrorCode(value: unknown): value is ErrorCode {
  return (
    typeof value === "string" && ERROR_CODES.some((code) => code === value)
  );
}

export function toAppError(value: unknown): AppError {
  if (
    typeof value === "object" &&
    value !== null &&
    "code" in value &&
    "message" in value &&
    isErrorCode(value.code) &&
    typeof value.message === "string"
  ) {
    return { code: value.code, message: value.message };
  }
  return { code: "failed", message: "Something went wrong. Try again." };
}

export const api: Api = {
  phoneStatus: () => invoke<PhoneStatus>("phone_status"),
  downloadTool: () => invoke<void>("download_tool"),
  scanPhone: (serial) => invoke<ScanResult>("scan_phone", { serial }),
  startBackup: (serial, folder, choices) =>
    invoke<BackupReport>("start_backup", { serial, folder, choices }),
  stopJob: () => invoke<void>("stop_job"),
  suggestFolder: (serial, model) =>
    invoke<Destination>("suggest_folder", { serial, model }),
  chooseFolder: () => invoke<string | null>("choose_folder"),
  checkFolder: (folder) => invoke<Destination>("check_folder", { folder }),
  openBackupFolder: () => invoke<void>("open_backup_folder"),
  stopAndClose: () => invoke<void>("stop_and_close"),
  findDuplicates: (folder) =>
    invoke<DuplicatesFound>("find_duplicates", { folder }),
  removeDuplicates: (folder, choices) =>
    invoke<DuplicatesRemoved>("remove_duplicates", { folder, choices }),
  onProgress: (handler) =>
    listen<Progress>("progress", (event) => {
      handler(event.payload);
    }),
  onToolProgress: (handler) =>
    listen<ToolProgress>("tool-progress", (event) => {
      handler(event.payload);
    }),
  onDuplicatesProgress: (handler) =>
    listen<DuplicatesProgress>("duplicatesProgress", (event) => {
      handler(event.payload);
    }),
  onCloseAsked: (handler) =>
    listen("close-asked", () => {
      handler();
    }),
};
