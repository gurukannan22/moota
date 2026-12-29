import { emit } from "@tauri-apps/api/event";
import { clearMocks, mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  api,
  toAppError,
  type BackupReport,
  type Destination,
  type PhoneStatus,
  type Progress,
  type ScanResult,
  type ToolProgress,
} from "./api";

interface RecordedCall {
  cmd: string;
  args: unknown;
}

afterEach(() => {
  clearMocks();
});

describe("toAppError", () => {
  it("recognises valid AppError objects for every known code", () => {
    const codes = ["busy", "stopped", "unplugged", "badInput", "failed"] as const;
    for (const code of codes) {
      expect(toAppError({ code, message: `msg for ${code}` })).toEqual({
        code,
        message: `msg for ${code}`,
      });
    }
  });

  it("turns unknown or malformed values into a plain failed error", () => {
    const fallback = {
      code: "failed",
      message: "Something went wrong. Try again.",
    };
    const badValues: unknown[] = [
      null,
      undefined,
      "boom",
      42,
      new Error("boom"),
      {},
      { code: "noTool", message: "removed code" },
      { code: "other", message: "unknown" },
      { code: "busy" },
      { code: "busy", message: 123 },
      { message: "no code" },
    ];
    for (const value of badValues) {
      expect(toAppError(value)).toEqual(fallback);
    }
  });
});

describe("api commands and events", () => {
  it("invokes every command with the expected name and arguments", async () => {
    mockWindows("main");
    const calls: RecordedCall[] = [];

    const phoneStatus: PhoneStatus = {
      state: "ready",
      phone: { serial: "S1", model: "Pixel 8" },
    };
    const scanResult: ScanResult = {
      phone: { serial: "S1", model: "Pixel 8" },
      kinds: [{ kind: "photos", files: 2, bytes: 100 }],
      files: 2,
      bytes: 100,
      refused: [],
      skipped: [],
    };
    const destination: Destination = {
      folder: "/home/u/Moota/Pixel 8",
      freeBytes: 5000,
      lastBackup: null,
    };
    const report: BackupReport = {
      finished: true,
      found: 2,
      copied: 2,
      copiedBytes: 100,
      alreadyHad: 0,
      kinds: ["photos"],
      leftOut: [],
      failed: [],
      refused: [],
      skipped: [],
      personal: [],
      personalLeftOut: [],
      folder: "/home/u/Moota/Pixel 8",
    };

    mockIPC((cmd, args) => {
      calls.push({ cmd, args });
      switch (cmd) {
        case "phone_status":
          return phoneStatus;
        case "download_tool":
          return undefined;
        case "scan_phone":
          return scanResult;
        case "start_backup":
          return report;
        case "stop_job":
          return undefined;
        case "suggest_folder":
          return destination;
        case "choose_folder":
          return "/chosen";
        case "check_folder":
          return destination;
        case "open_backup_folder":
          return undefined;
        case "stop_and_close":
          return undefined;
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    });

    expect(await api.phoneStatus()).toEqual(phoneStatus);
    await api.downloadTool();
    expect(await api.scanPhone("S1")).toEqual(scanResult);
    expect(
      await api.startBackup("S1", "/home/u/Moota/Pixel 8", {
        kinds: ["photos"],
        personal: ["messages", "calls"],
      }),
    ).toEqual(report);
    await api.stopJob();
    expect(await api.suggestFolder("S1", "Pixel 8")).toEqual(destination);
    expect(await api.chooseFolder()).toBe("/chosen");
    expect(await api.checkFolder("/chosen")).toEqual(destination);
    await api.openBackupFolder();
    await api.stopAndClose();

    expect(calls).toEqual([
      { cmd: "phone_status", args: {} },
      { cmd: "download_tool", args: {} },
      { cmd: "scan_phone", args: { serial: "S1" } },
      {
        cmd: "start_backup",
        args: {
          serial: "S1",
          folder: "/home/u/Moota/Pixel 8",
          choices: { kinds: ["photos"], personal: ["messages", "calls"] },
        },
      },
      { cmd: "stop_job", args: {} },
      { cmd: "suggest_folder", args: { serial: "S1", model: "Pixel 8" } },
      { cmd: "choose_folder", args: {} },
      { cmd: "check_folder", args: { folder: "/chosen" } },
      { cmd: "open_backup_folder", args: {} },
      { cmd: "stop_and_close", args: {} },
    ]);
  });

  it("receives mocked events and unsubscribes cleanly", async () => {
    mockWindows("main");
    mockIPC(() => undefined, { shouldMockEvents: true });

    const onProgress = vi.fn<(progress: Progress) => void>();
    const onToolProgress = vi.fn<(progress: ToolProgress) => void>();
    const onCloseAsked = vi.fn<() => void>();

    const unlistenProgress = await api.onProgress(onProgress);
    const unlistenTool = await api.onToolProgress(onToolProgress);
    const unlistenClose = await api.onCloseAsked(onCloseAsked);

    const progressPayload: Progress = {
      kind: "music",
      doneFiles: 1,
      totalFiles: 3,
      doneBytes: 10,
      totalBytes: 30,
      secondsLeft: 5,
    };
    const toolPayload: ToolProgress = { doneBytes: 12, totalBytes: 24 };

    await emit("progress", progressPayload);
    await emit("tool-progress", toolPayload);
    await emit("close-asked");

    expect(onProgress).toHaveBeenCalledWith(progressPayload);
    expect(onToolProgress).toHaveBeenCalledWith(toolPayload);
    expect(onCloseAsked).toHaveBeenCalledTimes(1);

    unlistenProgress();
    unlistenTool();
    unlistenClose();

    await emit("progress", progressPayload);
    await emit("tool-progress", toolPayload);
    await emit("close-asked");

    expect(onProgress).toHaveBeenCalledTimes(1);
    expect(onToolProgress).toHaveBeenCalledTimes(1);
    expect(onCloseAsked).toHaveBeenCalledTimes(1);
  });
});
