import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import {
  afterAll,
  afterEach,
  beforeAll,
  describe,
  expect,
  it,
  vi,
} from "vitest";
import type {
  Api,
  BackupReport,
  Destination,
  PhoneStatus,
  Progress,
  ScanResult,
  ToolProgress,
  UnlistenFn,
} from "./api";
import { App } from "./App";
import { stubDialog } from "./test-dialog";

let restoreDialog: (() => void) | null = null;

beforeAll(() => {
  restoreDialog = stubDialog();
});

afterAll(() => {
  restoreDialog?.();
});

afterEach(() => {
  vi.useRealTimers();
});

function createDeferred<T>() {
  let resolveFn: (value: T) => void = () => {
    throw new Error("Deferred not initialized");
  };
  let rejectFn: (reason: unknown) => void = () => {
    throw new Error("Deferred not initialized");
  };
  const promise = new Promise<T>((resolve, reject) => {
    resolveFn = resolve;
    rejectFn = reject;
  });
  return { promise, resolve: resolveFn, reject: rejectFn };
}

function createFakeApi(overrides: Partial<Api> = {}) {
  let progressHandler: ((p: Progress) => void) | null = null;
  let toolProgressHandler: ((p: ToolProgress) => void) | null = null;
  let closeHandler: (() => void) | null = null;
  const noopUnlisten: UnlistenFn = () => {};

  const api: Api = {
    phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
      Promise.resolve({ state: "noPhone" }),
    ),
    downloadTool: vi.fn<Api["downloadTool"]>(() => Promise.resolve()),
    scanPhone: vi.fn<Api["scanPhone"]>(() =>
      Promise.reject(new Error("unexpected scan")),
    ),
    startBackup: vi.fn<Api["startBackup"]>(() =>
      Promise.reject(new Error("unexpected backup")),
    ),
    stopJob: vi.fn<Api["stopJob"]>(() => Promise.resolve()),
    suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
      Promise.reject(new Error("unexpected suggest")),
    ),
    chooseFolder: vi.fn<Api["chooseFolder"]>(() => Promise.resolve(null)),
    checkFolder: vi.fn<Api["checkFolder"]>(() =>
      Promise.reject(new Error("unexpected check")),
    ),
    openBackupFolder: vi.fn<Api["openBackupFolder"]>(() => Promise.resolve()),
    stopAndClose: vi.fn<Api["stopAndClose"]>(() => Promise.resolve()),
    findDuplicates: vi.fn<Api["findDuplicates"]>(() =>
      Promise.reject(new Error("unexpected find duplicates")),
    ),
    removeDuplicates: vi.fn<Api["removeDuplicates"]>(() =>
      Promise.reject(new Error("unexpected remove duplicates")),
    ),
    onProgress: vi.fn<Api["onProgress"]>((cb) => {
      progressHandler = cb;
      return Promise.resolve(noopUnlisten);
    }),
    onToolProgress: vi.fn<Api["onToolProgress"]>((cb) => {
      toolProgressHandler = cb;
      return Promise.resolve(noopUnlisten);
    }),
    onDuplicatesProgress: vi.fn<Api["onDuplicatesProgress"]>(() =>
      Promise.resolve(noopUnlisten),
    ),
    onCloseAsked: vi.fn<Api["onCloseAsked"]>((cb) => {
      closeHandler = cb;
      return Promise.resolve(noopUnlisten);
    }),
    ...overrides,
  };

  return {
    api,
    emitProgress: (p: Progress) => {
      if (progressHandler !== null) {
        progressHandler(p);
      }
    },
    emitToolProgress: (p: ToolProgress) => {
      if (toolProgressHandler !== null) {
        toolProgressHandler(p);
      }
    },
    emitCloseAsked: () => {
      if (closeHandler !== null) {
        closeHandler();
      }
    },
  };
}

const sampleScan: ScanResult = {
  phone: { serial: "SER1", model: "Pixel 8" },
  kinds: [{ kind: "photos", files: 10, bytes: 100_000 }],
  files: 10,
  bytes: 100_000,
  refused: [],
  skipped: [],
};

const sampleDestination: Destination = {
  folder: "/Users/me/Moota/Pixel 8",
  freeBytes: 500_000_000,
  lastBackup: null,
};

const cleanReport: BackupReport = {
  finished: true,
  found: 10,
  copied: 10,
  copiedBytes: 100_000,
  alreadyHad: 0,
  kinds: ["photos"],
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
  folder: "/Users/me/Moota/Pixel 8",
};

function liveStatusRegion(): HTMLElement {
  const region = screen
    .getAllByRole("status")
    .find((el) => el.getAttribute("data-testid") !== "moota-says");
  if (!region) {
    throw new Error("Missing app status live region");
  }
  return region;
}

function expectOneMascotAndBubble(container: HTMLElement) {
  const imgs = container.querySelectorAll("img");
  expect(imgs.length).toBe(1);
  expect(imgs[0].parentElement).not.toBeNull();
  expect(container.querySelectorAll('[data-current="true"]').length).toBe(1);
}

async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
  });
}

describe("App", () => {
  it("walks connect, ready, copying, unplugged, copying, finished and moves focus on step changes", async () => {
    vi.useFakeTimers();

    const statuses: PhoneStatus[] = [
      { state: "noPhone" },
      { state: "ready", phone: { serial: "SER1", model: "Pixel 8" } },
      { state: "ready", phone: { serial: "SER1", model: "Pixel 8" } },
    ];
    let statusIndex = 0;

    const firstBackup = createDeferred<BackupReport>();
    const secondBackup = createDeferred<BackupReport>();
    let backupCall = 0;

    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() => {
        const next = statuses[Math.min(statusIndex, statuses.length - 1)];
        statusIndex += 1;
        return Promise.resolve(next);
      }),
      scanPhone: vi.fn<Api["scanPhone"]>(() => Promise.resolve(sampleScan)),
      suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
        Promise.resolve(sampleDestination),
      ),
      startBackup: vi.fn<Api["startBackup"]>(() => {
        backupCall += 1;
        return backupCall === 1 ? firstBackup.promise : secondBackup.promise;
      }),
    });

    const { container } = render(<App api={fake.api} />);

    // First load does not focus the heading.
    const connectHeading = screen.getByRole("heading", {
      level: 1,
      name: "Connect your phone",
    });
    expect(document.activeElement).not.toBe(connectHeading);

    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
    });

    // Next poll sees the phone and moves to ready.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });

    const readyHeading = screen.getByRole("heading", {
      level: 1,
      name: "Ready to back up Pixel 8",
    });
    expect(document.activeElement).toBe(readyHeading);

    // Start backup -> copying.
    fireEvent.click(screen.getByRole("button", { name: "Back up everything" }));

    const copyingHeading = screen.getByRole("heading", {
      level: 1,
      name: "Getting ready",
    });
    expect(document.activeElement).toBe(copyingHeading);

    // Progress updates live region at 41% and keeps it unchanged through 49%.
    act(() => {
      fake.emitProgress({
        kind: "photos",
        doneFiles: 4,
        totalFiles: 10,
        doneBytes: 41_000,
        totalBytes: 100_000,
        secondsLeft: 20,
      });
    });
    const liveRegion = liveStatusRegion();
    const liveAt41 = liveRegion.textContent;
    expect(liveAt41).toBe("40 percent done");

    act(() => {
      fake.emitProgress({
        kind: "photos",
        doneFiles: 5,
        totalFiles: 10,
        doneBytes: 49_000,
        totalBytes: 100_000,
        secondsLeft: 18,
      });
    });
    expect(liveRegion.textContent).toBe(liveAt41);

    act(() => {
      fake.emitProgress({
        kind: "photos",
        doneFiles: 5,
        totalFiles: 10,
        doneBytes: 50_000,
        totalBytes: 100_000,
        secondsLeft: 15,
      });
    });
    expect(liveRegion.textContent).toBe("50 percent done");

    // Cable pulled -> unplugged.
    await act(async () => {
      firstBackup.reject({ code: "unplugged", message: "Cable came out." });
      await Promise.resolve();
    });

    const unpluggedHeading = screen.getByRole("heading", {
      level: 1,
      name: "The cable came out",
    });
    expect(document.activeElement).toBe(unpluggedHeading);

    // Same phone comes back -> copying resumes automatically.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });

    expect(backupCall).toBe(2);
    expect(
      screen.getByRole("heading", { level: 1, name: "Copying photos" }),
    ).toBeTruthy();

    // Backup finishes -> finished.
    await act(async () => {
      secondBackup.resolve(cleanReport);
      await Promise.resolve();
    });

    const finishedHeading = screen.getByRole("heading", {
      level: 1,
      name: "Your files are backed up",
    });
    expect(document.activeElement).toBe(finishedHeading);
    expectOneMascotAndBubble(container);
    fireEvent.click(screen.getByRole("button", { name: "Open backup folder" }));
    expect(fake.api.openBackupFolder).toHaveBeenCalledTimes(1);
    await act(async () => {
      await Promise.resolve();
    });
    expect(container.textContent).not.toMatch(/connector|erase|safe to erase/i);
  });

  it("announces Tap Allow on your phone and Downloading Google's tool in the live region", async () => {
    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({ state: "unauthorized" }),
      ),
    });
    const first = render(<App api={fake.api} />);

    await screen.findByRole("heading", { name: "Tap Allow on your phone" });
    expect(liveStatusRegion().textContent).toBe("Tap Allow on your phone");
    first.unmount();

    const downloadDeferred = createDeferred<void>();
    const fakeNoTool = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({ state: "noTool" }),
      ),
      downloadTool: vi.fn<Api["downloadTool"]>(() => downloadDeferred.promise),
    });
    const second = render(<App api={fakeNoTool.api} />);
    await screen.findByRole("button", { name: "Download from Google" });
    fireEvent.click(
      screen.getByRole("button", { name: "Download from Google" }),
    );
    expect(liveStatusRegion().textContent).toBe("Downloading Google's tool");
    second.unmount();
  });

  it("sends pause only once when Pause is clicked and keeps the close dialog open when the job ends", async () => {
    const backupDeferred = createDeferred<BackupReport>();
    const stopJob = vi.fn<Api["stopJob"]>(() => Promise.resolve());
    const stopAndClose = vi.fn<Api["stopAndClose"]>(() => Promise.resolve());

    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({
          state: "ready",
          phone: { serial: "SER1", model: "Pixel 8" },
        }),
      ),
      scanPhone: vi.fn<Api["scanPhone"]>(() => Promise.resolve(sampleScan)),
      suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
        Promise.resolve(sampleDestination),
      ),
      startBackup: vi.fn<Api["startBackup"]>(() => backupDeferred.promise),
      stopJob,
      stopAndClose,
    });

    render(<App api={fake.api} />);

    await screen.findByRole("heading", { name: "Ready to back up Pixel 8" });
    fireEvent.click(screen.getByRole("button", { name: "Back up everything" }));

    const pauseButton = screen.getByRole("button", { name: "Pause" });
    fireEvent.click(pauseButton);
    fireEvent.click(pauseButton);
    expect(stopJob).toHaveBeenCalledTimes(1);
    expect(
      screen.getByRole("button", { name: "Pausing" }).hasAttribute("disabled"),
    ).toBe(true);

    // Open close question, then let backup finish while dialog is open.
    act(() => {
      fake.emitCloseAsked();
    });
    expect(
      screen.getByRole("dialog", { name: "Stop the backup and close?" }),
    ).toBeTruthy();

    await act(async () => {
      backupDeferred.resolve(cleanReport);
      await Promise.resolve();
    });

    expect(
      screen.getByRole("heading", { name: "Your files are backed up" }),
    ).toBeTruthy();
    expect(
      screen.getByRole("dialog", { name: "Stop and close Moota?" }),
    ).toBeTruthy();
    expect(
      screen.getByText("Anything still running will stop."),
    ).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Stop and close" }));
    await waitFor(() => {
      expect(stopAndClose).toHaveBeenCalledTimes(1);
    });
  });

  it("calls scanPhone while connected shows, moves to looking at 1,600 ms, and keeps moota-says on line 1", async () => {
    vi.useFakeTimers();
    const scanDeferred = createDeferred<ScanResult>();
    const scanPhone = vi.fn<Api["scanPhone"]>(() => scanDeferred.promise);
    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({
          state: "ready",
          phone: { serial: "SER1", model: "Pixel 8" },
        }),
      ),
      scanPhone,
      suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
        Promise.resolve(sampleDestination),
      ),
    });

    const { container } = render(<App api={fake.api} />);
    await flushMicrotasks();

    // scanPhone is called right away while the connected line shows.
    expect(scanPhone).toHaveBeenCalledTimes(1);
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "Yay, I found your Pixel 8!",
    );
    expect(screen.getByTestId("moota-says").textContent).toBe(
      "Yay, I found your Pixel 8!",
    );
    expectOneMascotAndBubble(container);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1599);
    });
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "Yay, I found your Pixel 8!",
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "I'm looking in every folder I can open.",
    );
    expect(screen.getByTestId("moota-says").textContent).toBe(
      "I'm looking in every folder I can open.",
    );

    // After 7 seconds the bubble moves to line 2, while moota-says stays on line 1.
    await act(async () => {
      await vi.advanceTimersByTimeAsync(7000);
    });
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "Lots to see here. A full phone can take a few minutes.",
    );
    expect(screen.getByTestId("moota-says").textContent).toBe(
      "I'm looking in every folder I can open.",
    );
  });

  it("goes straight to Ready when scan ends after 200 ms with nothing changing at 1,600 ms", async () => {
    vi.useFakeTimers();
    const scanDeferred = createDeferred<ScanResult>();
    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({
          state: "ready",
          phone: { serial: "SER1", model: "Pixel 8" },
        }),
      ),
      scanPhone: vi.fn<Api["scanPhone"]>(() => scanDeferred.promise),
      suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
        Promise.resolve(sampleDestination),
      ),
    });

    const { container } = render(<App api={fake.api} />);
    await flushMicrotasks();

    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "Yay, I found your Pixel 8!",
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
      scanDeferred.resolve(sampleScan);
    });
    await flushMicrotasks();

    expect(
      screen.getByRole("heading", { level: 1, name: "Ready to back up Pixel 8" }),
    ).toBeTruthy();
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "I found 10 files. Shall I pack them up?",
    );
    expectOneMascotAndBubble(container);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(
      screen.getByRole("heading", { level: 1, name: "Ready to back up Pixel 8" }),
    ).toBeTruthy();
    expect(container.querySelector('[data-current="true"]')?.textContent).toBe(
      "I found 10 files. Shall I pack them up?",
    );
  });

  it("renders exactly one elephant and one bubble on every screen and shows scan error details", async () => {
    vi.useFakeTimers();
    const backup1 = createDeferred<BackupReport>();
    const backup2 = createDeferred<BackupReport>();
    const backup3 = createDeferred<BackupReport>();
    let backupCall = 0;

    const fake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({
          state: "ready",
          phone: { serial: "SER1", model: "Pixel 8" },
        }),
      ),
      scanPhone: vi.fn<Api["scanPhone"]>(() => Promise.resolve(sampleScan)),
      suggestFolder: vi.fn<Api["suggestFolder"]>(() =>
        Promise.resolve(sampleDestination),
      ),
      startBackup: vi.fn<Api["startBackup"]>(() => {
        backupCall += 1;
        if (backupCall === 1) {
          return backup1.promise;
        }
        if (backupCall === 2) {
          return backup2.promise;
        }
        return backup3.promise;
      }),
    });

    const { container, unmount } = render(<App api={fake.api} />);
    // Connect
    expectOneMascotAndBubble(container);

    await flushMicrotasks();
    // Ready
    expect(
      screen.getByRole("heading", { name: "Ready to back up Pixel 8" }),
    ).toBeTruthy();
    expectOneMascotAndBubble(container);

    // Copying
    fireEvent.click(screen.getByRole("button", { name: "Back up everything" }));
    expectOneMascotAndBubble(container);

    // Paused
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    await act(async () => {
      backup1.reject({ code: "stopped", message: "Stopped." });
      await Promise.resolve();
    });
    expect(screen.getByRole("heading", { name: "Paused" })).toBeTruthy();
    expectOneMascotAndBubble(container);

    // Resume -> copying -> unplugged
    fireEvent.click(screen.getByRole("button", { name: "Carry on" }));
    await act(async () => {
      backup2.reject({ code: "unplugged", message: "Cable came out." });
      await Promise.resolve();
    });
    expect(
      screen.getByRole("heading", { name: "The cable came out" }),
    ).toBeTruthy();
    expectOneMascotAndBubble(container);

    // Reconnect -> copying -> problem
    await act(async () => {
      await vi.advanceTimersByTimeAsync(1500);
    });
    await act(async () => {
      backup3.reject({ code: "failed", message: "Disk full" });
      await Promise.resolve();
    });
    expect(
      screen.getByRole("heading", { name: "The backup stopped" }),
    ).toBeTruthy();
    expectOneMascotAndBubble(container);
    unmount();

    // Failed scan screen
    const techError = "exit status 126: find: exec stat: Argument list too long";
    const failScanFake = createFakeApi({
      phoneStatus: vi.fn<Api["phoneStatus"]>(() =>
        Promise.resolve({
          state: "ready",
          phone: { serial: "SER1", model: "Pixel 8" },
        }),
      ),
      scanPhone: vi.fn<Api["scanPhone"]>(() =>
        Promise.reject(Object.assign(new Error(techError), { code: "failed" })),
      ),
    });

    const failed = render(<App api={failScanFake.api} />);
    await flushMicrotasks();
    expectOneMascotAndBubble(failed.container);
    expect(screen.getByRole("alert").textContent).toBe(
      "Moota could not finish looking through your phone.",
    );
    expect(screen.getByText("Show details")).toBeTruthy();
    expect(screen.getByText(techError)).toBeTruthy();
  });
});
