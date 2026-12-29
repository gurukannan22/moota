import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  Api,
  AppError,
  BackupReport,
  Destination,
  PhoneInfo,
  PhoneStatus,
  Progress,
  ScanResult,
  ToolProgress,
  UnlistenFn,
} from "./api";
import { initialFlowState, reduceFlow, useBackupFlow } from "./flow";

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason: unknown) => void;
}

function deferred<T>(): Deferred<T> {
  let resolve: (value: T) => void = () => {};
  let reject: (reason: unknown) => void = () => {};
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const phoneA: PhoneInfo = { serial: "A", model: "Pixel 8" };
const phoneB: PhoneInfo = { serial: "B", model: "Galaxy S24" };

const sampleScan: ScanResult = {
  phone: phoneA,
  kinds: [
    { kind: "photos", files: 3, bytes: 300 },
    { kind: "videos", files: 0, bytes: 0 },
    { kind: "music", files: 1, bytes: 100 },
  ],
  files: 4,
  bytes: 400,
  refused: [],
  skipped: [],
};

const sampleDest: Destination = {
  folder: "/home/u/Moota/Pixel 8",
  freeBytes: 10_000,
  lastBackup: null,
};

const sampleReport: BackupReport = {
  finished: true,
  found: 4,
  copied: 4,
  copiedBytes: 400,
  alreadyHad: 0,
  kinds: ["photos", "music"],
  leftOut: [],
  failed: [],
  refused: [],
  skipped: [],
  personal: [
    { kind: "messages", saved: 0, attachments: 0, refused: null, problems: [] },
    { kind: "contacts", saved: 0, attachments: 0, refused: null, problems: [] },
    { kind: "calls", saved: 0, attachments: 0, refused: null, problems: [] },
    { kind: "calendar", saved: 0, attachments: 0, refused: null, problems: [] },
  ],
  personalLeftOut: [],
  folder: sampleDest.folder,
};

const sampleProgress: Progress = {
  kind: "photos",
  doneFiles: 1,
  totalFiles: 4,
  doneBytes: 100,
  totalBytes: 400,
  secondsLeft: null,
};

interface FakeApiHarness {
  api: Api;
  emitProgress: (progress: Progress) => void;
  emitToolProgress: (progress: ToolProgress) => void;
  unlistenProgress: ReturnType<typeof vi.fn<UnlistenFn>>;
  unlistenToolProgress: ReturnType<typeof vi.fn<UnlistenFn>>;
  phoneStatus: ReturnType<typeof vi.fn<Api["phoneStatus"]>>;
  downloadTool: ReturnType<typeof vi.fn<Api["downloadTool"]>>;
  scanPhone: ReturnType<typeof vi.fn<Api["scanPhone"]>>;
  startBackup: ReturnType<typeof vi.fn<Api["startBackup"]>>;
  stopJob: ReturnType<typeof vi.fn<Api["stopJob"]>>;
  suggestFolder: ReturnType<typeof vi.fn<Api["suggestFolder"]>>;
  chooseFolder: ReturnType<typeof vi.fn<Api["chooseFolder"]>>;
  checkFolder: ReturnType<typeof vi.fn<Api["checkFolder"]>>;
}

function makeFakeApi(): FakeApiHarness {
  let progressHandler: ((p: Progress) => void) | null = null;
  let toolHandler: ((p: ToolProgress) => void) | null = null;
  const unlistenProgress = vi.fn<UnlistenFn>();
  const unlistenToolProgress = vi.fn<UnlistenFn>();

  const phoneStatus = vi
    .fn<Api["phoneStatus"]>()
    .mockResolvedValue({ state: "noPhone" });
  const downloadTool = vi.fn<Api["downloadTool"]>().mockResolvedValue(undefined);
  const scanPhone = vi.fn<Api["scanPhone"]>().mockResolvedValue(sampleScan);
  const startBackup = vi
    .fn<Api["startBackup"]>()
    .mockResolvedValue(sampleReport);
  const stopJob = vi.fn<Api["stopJob"]>().mockResolvedValue(undefined);
  const suggestFolder = vi
    .fn<Api["suggestFolder"]>()
    .mockResolvedValue(sampleDest);
  const chooseFolder = vi.fn<Api["chooseFolder"]>().mockResolvedValue(null);
  const checkFolder = vi
    .fn<Api["checkFolder"]>()
    .mockResolvedValue(sampleDest);
  const openBackupFolder = vi
    .fn<Api["openBackupFolder"]>()
    .mockResolvedValue(undefined);
  const stopAndClose = vi.fn<Api["stopAndClose"]>().mockResolvedValue(undefined);
  const findDuplicates = vi
    .fn<Api["findDuplicates"]>()
    .mockRejectedValue(new Error("unexpected find duplicates"));
  const removeDuplicates = vi
    .fn<Api["removeDuplicates"]>()
    .mockRejectedValue(new Error("unexpected remove duplicates"));
  const onProgress = vi.fn<Api["onProgress"]>((handler) => {
    progressHandler = handler;
    return Promise.resolve(unlistenProgress);
  });
  const onToolProgress = vi.fn<Api["onToolProgress"]>((handler) => {
    toolHandler = handler;
    return Promise.resolve(unlistenToolProgress);
  });
  const onDuplicatesProgress = vi.fn<Api["onDuplicatesProgress"]>(() =>
    Promise.resolve(vi.fn<UnlistenFn>()),
  );
  const onCloseAsked = vi.fn<Api["onCloseAsked"]>(() =>
    Promise.resolve(vi.fn<UnlistenFn>()),
  );

  const api: Api = {
    phoneStatus,
    downloadTool,
    scanPhone,
    startBackup,
    stopJob,
    suggestFolder,
    chooseFolder,
    checkFolder,
    openBackupFolder,
    stopAndClose,
    findDuplicates,
    removeDuplicates,
    onProgress,
    onToolProgress,
    onDuplicatesProgress,
    onCloseAsked,
  };

  return {
    api,
    emitProgress: (progress) => progressHandler?.(progress),
    emitToolProgress: (progress) => toolHandler?.(progress),
    unlistenProgress,
    unlistenToolProgress,
    phoneStatus,
    downloadTool,
    scanPhone,
    startBackup,
    stopJob,
    suggestFolder,
    chooseFolder,
    checkFolder,
  };
}

async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("reduceFlow", () => {
  it("selects only kinds with files and ignores progress outside copying", () => {
    const scanning = reduceFlow(initialFlowState, {
      type: "scanStarted",
      phone: phoneA,
    });
    const ready = reduceFlow(scanning, {
      type: "scanSucceeded",
      scan: sampleScan,
      destination: sampleDest,
    });
    expect(ready).toMatchObject({
      step: "ready",
      selected: ["photos", "music"],
      selectedPersonal: ["messages", "contacts", "calls", "calendar"],
    });
    expect(reduceFlow(ready, { type: "progress", progress: sampleProgress })).toBe(
      ready,
    );
  });

  it("keeps personal choices through pause and reconnect", () => {
    const ready = reduceFlow(reduceFlow(initialFlowState, { type: "scanStarted", phone: phoneA }), {
      type: "scanSucceeded", scan: sampleScan, destination: sampleDest,
    });
    const personal = ["messages", "calendar"] as const;
    const copying = reduceFlow(ready, {
      type: "backupStarted", phone: phoneA, folder: sampleDest.folder,
      kinds: ["photos"], personal: [...personal], progress: null,
    });
    const paused = reduceFlow(copying, { type: "backupStopped" });
    expect(paused).toMatchObject({ step: "paused", personal });
    const unplugged = reduceFlow(copying, { type: "backupUnplugged" });
    expect(unplugged).toMatchObject({ step: "unplugged", personal });
  });

  it("tags connect errors with where they came from", () => {
    const err: AppError = { code: "failed", message: "boom" };
    expect(
      reduceFlow(initialFlowState, { type: "connectError", error: err }),
    ).toMatchObject({ error: { ...err, during: "status" } });

    const downloading = reduceFlow(initialFlowState, {
      type: "downloadStarted",
    });
    expect(
      reduceFlow(downloading, { type: "downloadEnded", error: err }),
    ).toMatchObject({ error: { ...err, during: "download" } });

    const scanning = reduceFlow(initialFlowState, {
      type: "scanStarted",
      phone: phoneA,
    });
    expect(
      reduceFlow(scanning, { type: "scanFailed", error: err }),
    ).toMatchObject({ error: { ...err, during: "scan" } });
  });
});

describe("useBackupFlow", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("polls without overlap, scans ready phone automatically, and stops polling while ready", async () => {
    const harness = makeFakeApi();
    const slowPoll = deferred<PhoneStatus>();
    harness.phoneStatus.mockReturnValueOnce(slowPoll.promise);
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    // Waiting longer while phoneStatus is still pending must not start an overlapping call.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    act(() => {
      slowPoll.resolve({ state: "noPhone" });
    });
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    // Next poll runs 1.5s after the previous answer arrived.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1499);
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await flushMicrotasks();

    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);
    expect(harness.scanPhone).toHaveBeenCalledWith("A");
    expect(harness.suggestFolder).toHaveBeenCalledWith("A", "Pixel 8");
    expect(result.current.state).toMatchObject({ step: "ready" });

    // Polling stops while in ready state.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);
  });

  it("handles several phones and lets the person choose a ready one", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValue({
      state: "several",
      phones: [
        { serial: "A", model: "Pixel 8", ready: true },
        { serial: "B", model: "Galaxy S24", ready: false },
      ],
    });

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "connect" });

    // Choosing an unready phone does nothing.
    act(() => {
      result.current.choosePhone("B");
    });
    expect(harness.scanPhone).not.toHaveBeenCalled();

    // Choosing twice in one tick calls scanPhone only once.
    act(() => {
      result.current.choosePhone("A");
      result.current.choosePhone("A");
    });
    await flushMicrotasks();
    expect(harness.scanPhone).toHaveBeenCalledTimes(1);
    expect(harness.scanPhone).toHaveBeenCalledWith("A");
    expect(result.current.state).toMatchObject({ step: "ready" });
  });

  it("keeps polling after a failed scan in the same batch, waits 1.5s, and clears error on unplug", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValue({ state: "ready", phone: phoneA });
    const failErr: AppError = { code: "failed", message: "scan broke" };
    harness.scanPhone.mockRejectedValueOnce(failErr);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      error: { ...failErr, during: "scan" },
    });
    expect(harness.scanPhone).toHaveBeenCalledTimes(1);
    // A2: must NOT poll immediately after the failed scan.
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    // A1: polling MUST still be alive after 1.5s, and must NOT re-scan in a loop.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1499);
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);
    expect(harness.scanPhone).toHaveBeenCalledTimes(1);
    // A6: scan error stays while the same phone is still connected.
    expect(result.current.state).toMatchObject({
      step: "connect",
      error: { ...failErr, during: "scan" },
    });

    // Unplugging clears both the error and the block.
    harness.phoneStatus.mockResolvedValueOnce({ state: "noPhone" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      status: { state: "noPhone" },
      error: null,
    });

    // Replugging scans again.
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    harness.scanPhone.mockResolvedValueOnce(sampleScan);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(harness.scanPhone).toHaveBeenCalledTimes(2);
    expect(result.current.state).toMatchObject({ step: "ready" });
  });

  it("returns to connect without an error when scan reports unplugged and waits before polling", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    harness.scanPhone.mockRejectedValueOnce({
      code: "unplugged",
      message: "gone",
    });

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(result.current.state).toEqual({
      step: "connect",
      status: { state: "noPhone" },
      error: null,
      download: null,
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    harness.phoneStatus.mockResolvedValueOnce({ state: "noPhone" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);
  });

  it("handles folder cancel, error preserving destination, empty selection refusal, and retry", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValue({ state: "ready", phone: phoneA });
    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "ready" });

    // Cancelled picker changes nothing.
    harness.chooseFolder.mockResolvedValueOnce(null);
    act(() => {
      result.current.chooseFolder();
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "ready",
      destination: sampleDest,
      error: null,
    });

    // checkFolder error preserves the old destination and displays the message.
    const badFolder: AppError = {
      code: "badInput",
      message: "Choose a folder, not a file.",
    };
    harness.chooseFolder.mockResolvedValueOnce("/a-file");
    harness.checkFolder.mockRejectedValueOnce(badFolder);
    act(() => {
      result.current.chooseFolder();
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "ready",
      destination: sampleDest,
      error: badFolder,
    });

    // Empty kind selection refuses to start backup.
    act(() => {
      result.current.toggleKind("photos");
      result.current.toggleKind("music");
      result.current.togglePersonalKind("messages");
      result.current.togglePersonalKind("contacts");
      result.current.togglePersonalKind("calls");
      result.current.togglePersonalKind("calendar");
    });
    act(() => {
      result.current.startBackup();
    });
    expect(harness.startBackup).not.toHaveBeenCalled();
    expect(result.current.state).toMatchObject({
      step: "ready",
      error: { code: "badInput" },
    });

    // Selecting again and calling startBackup twice in one tick starts only once.
    act(() => {
      result.current.toggleKind("photos");
      result.current.togglePersonalKind("calls");
    });
    const backupRun = deferred<BackupReport>();
    harness.startBackup.mockReturnValueOnce(backupRun.promise);
    act(() => {
      result.current.startBackup();
      result.current.startBackup();
    });
    expect(harness.startBackup).toHaveBeenCalledTimes(1);
    expect(result.current.state).toMatchObject({ step: "copying" });

    // Unexpected stopped (without pressing pause) goes to problem, not paused.
    act(() => {
      backupRun.reject({ code: "stopped", message: "Stopped." });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "problem" });

    // tryAgain in problem restarts the backup.
    harness.startBackup.mockResolvedValueOnce(sampleReport);
    act(() => {
      result.current.tryAgain();
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "finished" });
    expect(harness.startBackup).toHaveBeenNthCalledWith(2, "A", sampleDest.folder, {
      kinds: ["photos"],
      personal: ["calls"],
    });
  });

  it("starts a personal-only backup and refuses when neither choice is selected", async () => {
    const personalHarness = makeFakeApi();
    personalHarness.phoneStatus.mockResolvedValue({ state: "ready", phone: phoneA });
    const personalHook = renderHook(() => useBackupFlow(personalHarness.api));
    await flushMicrotasks();
    act(() => {
      personalHook.result.current.toggleKind("photos");
      personalHook.result.current.toggleKind("music");
      personalHook.result.current.togglePersonalKind("messages");
      personalHook.result.current.togglePersonalKind("calls");
      personalHook.result.current.togglePersonalKind("calendar");
    });
    act(() => {
      personalHook.result.current.startBackup();
    });
    expect(personalHarness.startBackup).toHaveBeenCalledWith("A", sampleDest.folder, {
      kinds: [],
      personal: ["contacts"],
    });
    await flushMicrotasks();
    personalHook.unmount();

    const emptyHarness = makeFakeApi();
    emptyHarness.phoneStatus.mockResolvedValue({ state: "ready", phone: phoneA });
    const emptyHook = renderHook(() => useBackupFlow(emptyHarness.api));
    await flushMicrotasks();
    act(() => {
      emptyHook.result.current.toggleKind("photos");
      emptyHook.result.current.toggleKind("music");
      for (const kind of ["messages", "contacts", "calls", "calendar"] as const) {
        emptyHook.result.current.togglePersonalKind(kind);
      }
    });
    act(() => {
      emptyHook.result.current.startBackup();
    });
    expect(emptyHarness.startBackup).not.toHaveBeenCalled();
    expect(emptyHook.result.current.state).toMatchObject({
      step: "ready",
      error: { code: "badInput", message: "Choose at least one kind to back up." },
    });
    emptyHook.unmount();
  });

  it("resumes unplugged backup only when the same serial is ready and updates status while waiting", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    const firstBackup = deferred<BackupReport>();
    harness.startBackup.mockReturnValueOnce(firstBackup.promise);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    act(() => {
      result.current.startBackup();
    });
    const choices = { kinds: ["photos", "music"], personal: ["messages", "contacts", "calls", "calendar"] };
    expect(harness.startBackup).toHaveBeenNthCalledWith(1, "A", sampleDest.folder, choices);
    act(() => {
      harness.emitProgress(sampleProgress);
    });
    act(() => {
      firstBackup.reject({ code: "unplugged", message: "gone" });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "unplugged",
      status: null,
    });
    // A2: entering unplugged must wait 1.5s before polling.
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);

    // A7: unauthorized status while waiting is recorded on unplugged state.
    harness.phoneStatus.mockResolvedValueOnce({ state: "unauthorized" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);
    expect(result.current.state).toMatchObject({
      step: "unplugged",
      status: { state: "unauthorized" },
    });

    // A different phone ready must NOT continue the backup.
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneB });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(3);
    expect(harness.startBackup).toHaveBeenCalledTimes(1);
    expect(result.current.state).toMatchObject({
      step: "unplugged",
      status: { state: "ready", phone: phoneB },
    });

    // Several phones including ours with ready: true resumes the backup automatically.
    harness.phoneStatus.mockResolvedValueOnce({
      state: "several",
      phones: [
        { serial: "B", model: "Galaxy S24", ready: true },
        { serial: "A", model: "Pixel 8", ready: true },
      ],
    });
    harness.startBackup.mockResolvedValueOnce(sampleReport);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(harness.startBackup).toHaveBeenCalledTimes(2);
    expect(harness.startBackup).toHaveBeenNthCalledWith(2, "A", sampleDest.folder, choices);
    expect(result.current.state).toMatchObject({ step: "finished" });
  });

  it("handles pause calling stopJob once, pause failure, pause racing finish, and resume", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    const backup1 = deferred<BackupReport>();
    harness.startBackup.mockReturnValueOnce(backup1.promise);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    act(() => {
      result.current.startBackup();
    });
    const choices = { kinds: ["photos", "music"], personal: ["messages", "contacts", "calls", "calendar"] };
    expect(harness.startBackup).toHaveBeenNthCalledWith(1, "A", sampleDest.folder, choices);

    // If stopJob rejects, pausing clears so user can try again.
    harness.stopJob.mockRejectedValueOnce(new Error("rpc fail"));
    act(() => {
      result.current.pause();
    });
    expect(result.current.state).toMatchObject({
      step: "copying",
      pausing: true,
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "copying",
      pausing: false,
    });

    // Pause calls stopJob once even if clicked twice, and waits for stopped rejection.
    harness.stopJob.mockResolvedValueOnce(undefined);
    act(() => {
      result.current.pause();
      result.current.pause();
    });
    expect(harness.stopJob).toHaveBeenCalledTimes(2);
    expect(result.current.state).toMatchObject({
      step: "copying",
      pausing: true,
    });

    act(() => {
      backup1.reject({ code: "stopped", message: "Stopped." });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "paused" });

    // Resume twice in one tick starts only once; pause racing with finish goes to finished.
    const backup2 = deferred<BackupReport>();
    harness.startBackup.mockReturnValueOnce(backup2.promise);
    act(() => {
      result.current.resume();
      result.current.resume();
    });
    expect(harness.startBackup).toHaveBeenCalledTimes(2);
    expect(harness.startBackup).toHaveBeenNthCalledWith(2, "A", sampleDest.folder, choices);
    act(() => {
      result.current.pause();
    });
    act(() => {
      backup2.resolve(sampleReport);
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "finished" });
  });

  it("goes to paused instead of unplugged when cable is pulled after pause", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    const backup = deferred<BackupReport>();
    harness.startBackup.mockReturnValueOnce(backup.promise);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    act(() => {
      result.current.startBackup();
    });
    act(() => {
      result.current.pause();
    });
    act(() => {
      backup.reject({ code: "unplugged", message: "gone" });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({ step: "paused" });
    // Must not auto-restart even if phoneStatus becomes ready.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(harness.startBackup).toHaveBeenCalledTimes(1);
  });

  it("ignores startOver while scanning, copying, or downloading a tool", async () => {
    // While scanning.
    const scanHarness = makeFakeApi();
    scanHarness.phoneStatus.mockResolvedValueOnce({
      state: "ready",
      phone: phoneA,
    });
    const slowScan = deferred<ScanResult>();
    scanHarness.scanPhone.mockReturnValueOnce(slowScan.promise);
    const scanHook = renderHook(() => useBackupFlow(scanHarness.api));
    await flushMicrotasks();
    expect(scanHook.result.current.state).toMatchObject({ step: "scanning" });
    act(() => {
      scanHook.result.current.startOver();
    });
    expect(scanHook.result.current.state).toMatchObject({ step: "scanning" });

    // While copying.
    const copyHarness = makeFakeApi();
    copyHarness.phoneStatus.mockResolvedValueOnce({
      state: "ready",
      phone: phoneA,
    });
    const slowBackup = deferred<BackupReport>();
    copyHarness.startBackup.mockReturnValueOnce(slowBackup.promise);
    const copyHook = renderHook(() => useBackupFlow(copyHarness.api));
    await flushMicrotasks();
    act(() => {
      copyHook.result.current.startBackup();
    });
    expect(copyHook.result.current.state).toMatchObject({ step: "copying" });
    act(() => {
      copyHook.result.current.startOver();
    });
    expect(copyHook.result.current.state).toMatchObject({ step: "copying" });

    // While downloading tool.
    const dlHarness = makeFakeApi();
    dlHarness.phoneStatus.mockResolvedValue({ state: "noTool" });
    const dl = deferred<void>();
    dlHarness.downloadTool.mockReturnValueOnce(dl.promise);
    const dlHook = renderHook(() => useBackupFlow(dlHarness.api));
    await flushMicrotasks();
    act(() => {
      dlHook.result.current.downloadTool();
      dlHook.result.current.downloadTool();
    });
    expect(dlHarness.downloadTool).toHaveBeenCalledTimes(1);
    act(() => {
      dlHook.result.current.startOver();
    });
    expect(dlHook.result.current.state).toMatchObject({
      step: "connect",
      download: "starting",
    });
  });

  it("keeps poll errors separate from download state and clears them on the next good poll", async () => {
    const harness = makeFakeApi();
    harness.phoneStatus.mockResolvedValueOnce({ state: "noTool" });
    const dl = deferred<void>();
    harness.downloadTool.mockReturnValueOnce(dl.promise);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    act(() => {
      result.current.downloadTool();
    });
    act(() => {
      harness.emitToolProgress({ doneBytes: 50, totalBytes: 100 });
    });

    // A poll failure must NOT wipe download progress.
    const pollErr: AppError = { code: "failed", message: "status failed" };
    harness.phoneStatus.mockRejectedValueOnce(pollErr);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      error: { ...pollErr, during: "status" },
      download: { doneBytes: 50, totalBytes: 100 },
    });

    // Next good poll clears the poll error while keeping download intact.
    harness.phoneStatus.mockResolvedValueOnce({ state: "noTool" });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      error: null,
      download: { doneBytes: 50, totalBytes: 100 },
    });

    act(() => {
      result.current.stopDownload();
    });
    expect(harness.stopJob).toHaveBeenCalledTimes(1);
    act(() => {
      dl.reject({ code: "stopped", message: "Stopped." });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      download: null,
      error: null,
    });
  });

  it("ignores late answers and removes listeners resolved after unmount", async () => {
    const harness = makeFakeApi();
    const lateUnlistenProgress = deferred<UnlistenFn>();
    const lateUnlistenTool = deferred<UnlistenFn>();
    const unlistenP = vi.fn<UnlistenFn>();
    const unlistenT = vi.fn<UnlistenFn>();
    harness.api.onProgress = vi.fn<Api["onProgress"]>(
      () => lateUnlistenProgress.promise,
    );
    harness.api.onToolProgress = vi.fn<Api["onToolProgress"]>(
      () => lateUnlistenTool.promise,
    );

    const slowScan = deferred<ScanResult>();
    harness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    harness.scanPhone.mockReturnValueOnce(slowScan.promise);

    const { unmount } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    unmount();

    // Unlisten promises resolving after unmount must still be called.
    act(() => {
      lateUnlistenProgress.resolve(unlistenP);
      lateUnlistenTool.resolve(unlistenT);
      slowScan.resolve(sampleScan);
    });
    await flushMicrotasks();
    expect(unlistenP).toHaveBeenCalledTimes(1);
    expect(unlistenT).toHaveBeenCalledTimes(1);
  });

  it("ignores late answers after unmount during download and backup", async () => {
    const dlHarness = makeFakeApi();
    dlHarness.phoneStatus.mockResolvedValue({ state: "noTool" });
    const dl = deferred<void>();
    dlHarness.downloadTool.mockReturnValueOnce(dl.promise);
    const dlHook = renderHook(() => useBackupFlow(dlHarness.api));
    await flushMicrotasks();
    act(() => {
      dlHook.result.current.downloadTool();
    });
    dlHook.unmount();
    act(() => {
      dl.resolve(undefined);
    });
    await flushMicrotasks();

    const bkHarness = makeFakeApi();
    bkHarness.phoneStatus.mockResolvedValueOnce({ state: "ready", phone: phoneA });
    const bk = deferred<BackupReport>();
    bkHarness.startBackup.mockReturnValueOnce(bk.promise);
    const bkHook = renderHook(() => useBackupFlow(bkHarness.api));
    await flushMicrotasks();
    act(() => {
      bkHook.result.current.startBackup();
    });
    bkHook.unmount();
    act(() => {
      bk.resolve(sampleReport);
    });
    await flushMicrotasks();
  });

  it("keeps one polling chain and one active listener set under StrictMode", async () => {
    const harness = makeFakeApi();
    const firstPoll = deferred<PhoneStatus>();
    const secondPoll = deferred<PhoneStatus>();
    harness.phoneStatus
      .mockReturnValueOnce(firstPoll.promise)
      .mockReturnValueOnce(secondPoll.promise);

    const { result, unmount } = renderHook(() => useBackupFlow(harness.api), {
      reactStrictMode: true,
    });
    await flushMicrotasks();

    // StrictMode mounts twice and cleans up the first mount's listeners.
    expect(harness.unlistenProgress).toHaveBeenCalledTimes(1);
    expect(harness.unlistenToolProgress).toHaveBeenCalledTimes(1);

    act(() => {
      firstPoll.resolve({ state: "ready", phone: phoneA });
    });
    await flushMicrotasks();
    // Ignored because mount #1 was cleaned up.
    expect(harness.scanPhone).not.toHaveBeenCalled();

    act(() => {
      secondPoll.resolve({ state: "ready", phone: phoneA });
    });
    await flushMicrotasks();
    expect(harness.scanPhone).toHaveBeenCalledTimes(1);
    expect(result.current.state).toMatchObject({ step: "ready" });

    unmount();
    expect(harness.unlistenProgress).toHaveBeenCalledTimes(2);
    expect(harness.unlistenToolProgress).toHaveBeenCalledTimes(2);
  });

  it("retries immediately on tryAgain when status is null and ignores a late answer from the older look", async () => {
    const harness = makeFakeApi();
    const initialErr: AppError = { code: "failed", message: "lookup failed" };
    const stalePoll = deferred<PhoneStatus>();
    const freshPoll = deferred<PhoneStatus>();
    harness.phoneStatus
      .mockRejectedValueOnce(initialErr)
      .mockReturnValueOnce(stalePoll.promise)
      .mockReturnValueOnce(freshPoll.promise);

    const { result } = renderHook(() => useBackupFlow(harness.api));
    await flushMicrotasks();
    expect(harness.phoneStatus).toHaveBeenCalledTimes(1);
    expect(result.current.state).toMatchObject({
      step: "connect",
      status: null,
      error: { ...initialErr, during: "status" },
    });

    // First tryAgain clears the error and asks immediately without waiting 1.5s.
    act(() => {
      result.current.tryAgain();
    });
    expect(result.current.state).toMatchObject({
      step: "connect",
      status: null,
      error: null,
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(2);

    // Second tryAgain while the older look is still pending cancels it and starts a new one.
    act(() => {
      result.current.tryAgain();
    });
    expect(harness.phoneStatus).toHaveBeenCalledTimes(3);

    // A late answer from the older look must be ignored.
    act(() => {
      stalePoll.resolve({ state: "ready", phone: phoneB });
    });
    await flushMicrotasks();
    expect(harness.scanPhone).not.toHaveBeenCalled();
    expect(result.current.state).toMatchObject({
      step: "connect",
      status: null,
      error: null,
    });

    // Only the latest look updates the state.
    act(() => {
      freshPoll.resolve({ state: "noPhone" });
    });
    await flushMicrotasks();
    expect(result.current.state).toMatchObject({
      step: "connect",
      status: { state: "noPhone" },
      error: null,
    });
  });
});
