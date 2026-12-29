import { act, renderHook } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { BackupReport, Kind, PhoneInfo, Progress, ScanResult } from "./api";
import type { ConnectError, FlowState } from "./flow";
import { JUST_CONNECTED_MS, poseOf, stageOf, useJustConnected } from "./talk";
import { TALK } from "./words";

const phone: PhoneInfo = { serial: "S1", model: "Pixel 8" };

const baseScan: ScanResult = {
  phone,
  kinds: [{ kind: "photos", files: 3, bytes: 300 }],
  files: 3,
  bytes: 300,
  refused: [],
  skipped: [],
};

const baseProgress: Progress = {
  kind: "photos",
  doneFiles: 1,
  totalFiles: 3,
  doneBytes: 100,
  totalBytes: 300,
  secondsLeft: 10,
};

const baseReport: BackupReport = {
  finished: true,
  found: 3,
  copied: 3,
  copiedBytes: 300,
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
  folder: "/backup",
};

const statusError: ConnectError = {
  code: "failed",
  message: "status boom",
  during: "status",
};
const downloadError: ConnectError = {
  code: "failed",
  message: "download boom",
  during: "download",
};
const scanError: ConnectError = {
  code: "failed",
  message: "scan boom",
  during: "scan",
};

function connectState(
  overrides: Partial<Extract<FlowState, { step: "connect" }>> = {},
): FlowState {
  return {
    step: "connect",
    status: null,
    error: null,
    download: null,
    ...overrides,
  };
}

describe("stageOf", () => {
  it("prioritises download, unauthorized, offline, and error on connect", () => {
    // Download beats unauthorized, offline, and errors.
    expect(
      stageOf(
        connectState({
          download: "starting",
          status: { state: "unauthorized" },
          error: scanError,
        }),
        false,
      ),
    ).toBe("fetchingTool");
    expect(
      stageOf(
        connectState({
          download: { doneBytes: 50, totalBytes: 100 },
          status: { state: "offline" },
          error: statusError,
        }),
        false,
      ),
    ).toBe("fetchingTool");

    // Unauthorized beats error.
    expect(
      stageOf(
        connectState({
          status: { state: "unauthorized" },
          error: scanError,
        }),
        false,
      ),
    ).toBe("allow");

    // Offline beats error.
    expect(
      stageOf(
        connectState({
          status: { state: "offline" },
          error: scanError,
        }),
        false,
      ),
    ).toBe("offline");

    // Error splits on where it came from.
    expect(stageOf(connectState({ error: scanError }), false)).toBe(
      "scanProblem",
    );
    expect(stageOf(connectState({ error: statusError }), false)).toBe(
      "connectProblem",
    );
    expect(stageOf(connectState({ error: downloadError }), false)).toBe(
      "connectProblem",
    );
    expect(
      stageOf(
        connectState({
          status: { state: "noTool" },
          error: statusError,
        }),
        false,
      ),
    ).toBe("connectProblem");
  });

  it("maps remaining connect statuses", () => {
    expect(
      stageOf(connectState({ status: { state: "noTool" } }), false),
    ).toBe("toolNeeded");
    expect(
      stageOf(connectState({ status: { state: "noPhone" } }), false),
    ).toBe("noPhone");
    expect(
      stageOf(
        connectState({
          status: {
            state: "several",
            phones: [{ serial: "S1", model: "Pixel 8", ready: true }],
          },
        }),
        false,
      ),
    ).toBe("several");
    expect(stageOf(connectState({ status: null }), false)).toBe("starting");
    expect(
      stageOf(connectState({ status: { state: "ready", phone } }), false),
    ).toBe("starting");
  });

  it("maps scanning and ready", () => {
    expect(stageOf({ step: "scanning", phone }, true)).toBe("connected");
    expect(stageOf({ step: "scanning", phone }, false)).toBe("looking");

    expect(
      stageOf(
        {
          step: "ready",
          phone,
          scan: baseScan,
          destination: { folder: "/backup", freeBytes: 1000, lastBackup: null },
          selected: ["photos"],
          selectedPersonal: [],
          error: null,
        },
        false,
      ),
    ).toBe("ready");

    expect(
      stageOf(
        {
          step: "ready",
          phone,
          scan: {
            ...baseScan,
            kinds: [{ kind: "photos", files: 0, bytes: 0 }],
            files: 0,
            bytes: 0,
          },
          destination: { folder: "/backup", freeBytes: 1000, lastBackup: null },
          selected: [],
          selectedPersonal: [],
          error: null,
        },
        false,
      ),
    ).toBe("nothingFound");
  });

  it("maps copying, paused, and unplugged", () => {
    const kinds: readonly Kind[] = [
      "photos",
      "videos",
      "music",
      "documents",
      "chats",
      "other",
    ];
    expect(
      stageOf(
        {
          step: "copying",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: baseProgress,
          pausing: true,
        },
        false,
      ),
    ).toBe("pausing");
    expect(
      stageOf(
        {
          step: "copying",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: null,
          pausing: false,
        },
        false,
      ),
    ).toBe("workingOut");
    for (const kind of kinds) {
      expect(
        stageOf(
          {
            step: "copying",
            phone,
            folder: "/backup",
            kinds: [kind],
            personal: [],
            progress: { ...baseProgress, kind },
            pausing: false,
          },
          false,
        ),
      ).toBe(kind);
    }

    expect(
      stageOf(
        {
          step: "paused",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: baseProgress,
        },
        false,
      ),
    ).toBe("paused");

    expect(
      stageOf(
        {
          step: "unplugged",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: baseProgress,
          status: { state: "unauthorized" },
        },
        false,
      ),
    ).toBe("allowAgain");
    expect(
      stageOf(
        {
          step: "unplugged",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: baseProgress,
          status: null,
        },
        false,
      ),
    ).toBe("unplugged");
    expect(
      stageOf(
        {
          step: "unplugged",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          progress: baseProgress,
          status: { state: "offline" },
        },
        false,
      ),
    ).toBe("unplugged");
  });

  it("maps each personal progress kind to its exact saving stage", () => {
    const stages = [
      ["messages", "savingMessages"],
      ["contacts", "savingContacts"],
      ["calls", "savingCalls"],
      ["calendar", "savingCalendar"],
    ] as const;
    for (const [kind, expected] of stages) {
      expect(stageOf({
        step: "copying",
        phone,
        folder: "/backup",
        kinds: ["photos"],
        personal: [kind],
        progress: { ...baseProgress, kind: "photos", personal: { kind } },
        pausing: false,
      }, false)).toBe(expected);
    }
  });

  it("maps finished so someLeft refuses allPacked and beats nothingNew", () => {
    expect(
      stageOf(
        { step: "finished", phone, report: { ...baseReport, finished: false } },
        false,
      ),
    ).toBe("notFinished");

    expect(stageOf({ step: "finished", phone, report: baseReport }, false)).toBe(
      "allPacked",
    );

    const singleProblems: BackupReport[] = [
      { ...baseReport, failed: [{ path: "a.jpg", reason: "Read error" }] },
      { ...baseReport, refused: ["find: /data: Permission denied"] },
      { ...baseReport, skipped: ["SD card: I/O error"] },
      { ...baseReport, leftOut: [{ kind: "videos", files: 1, bytes: 100 }] },
    ];
    for (const report of singleProblems) {
      expect(stageOf({ step: "finished", phone, report }, false)).toBe(
        "someLeft",
      );
    }

    // someLeft wins over nothingNew.
    expect(
      stageOf(
        {
          step: "finished",
          phone,
          report: {
            ...baseReport,
            copied: 0,
            copiedBytes: 0,
            alreadyHad: 5,
            leftOut: [{ kind: "music", files: 1, bytes: 10 }],
          },
        },
        false,
      ),
    ).toBe("someLeft");

    expect(
      stageOf(
        {
          step: "finished",
          phone,
          report: {
            ...baseReport,
            copied: 0,
            copiedBytes: 0,
            alreadyHad: 5,
          },
        },
        false,
      ),
    ).toBe("nothingNew");

    // Finished with copied 0 and alreadyHad 0 packed nothing.
    expect(
      stageOf(
        {
          step: "finished",
          phone,
          report: {
            ...baseReport,
            copied: 0,
            copiedBytes: 0,
            alreadyHad: 0,
          },
        },
        false,
      ),
    ).toBe("nothingFound");

    for (const alreadyHad of [5, 0]) {
      const personalSaved = {
        ...baseReport,
        copied: 0,
        copiedBytes: 0,
        alreadyHad,
        personal: baseReport.personal.map((item) => item.kind === "contacts" ? { ...item, saved: 1 } : item),
      };
      expect(stageOf({ step: "finished", phone, report: personalSaved }, false)).toBe("allPacked");
    }

    expect(
      stageOf(
        {
          step: "problem",
          phone,
          folder: "/backup",
          kinds: ["photos"],
          personal: [],
          error: { code: "failed", message: "boom" },
        },
        false,
      ),
    ).toBe("backupProblem");
  });
});

describe("poseOf", () => {
  it.each([
    ["messages", "savingMessages", "chats"],
    ["contacts", "savingContacts", "contacts"],
    ["calls", "savingCalls", "contacts"],
    ["calendar", "savingCalendar", "documents"],
  ] as const)(
    "gives %s its own pose, also while pausing",
    (kind, stage, pose) => {
      const state: FlowState = {
        step: "copying",
        phone,
        folder: "/backup",
        kinds: ["photos"],
        personal: [kind],
        progress: { ...baseProgress, kind: "photos", personal: { kind } },
        pausing: true,
      };
      expect(poseOf(state, stage)).toBe(pose);
      // Pausing keeps the pose of the work, so only the progress can tell it apart here.
      expect(poseOf(state, "pausing")).toBe(pose);
    },
  );

  it("keeps the copying kind pose or uses looking when progress is null", () => {
    expect(
      poseOf(
        {
          step: "copying",
          phone,
          folder: "/backup",
          kinds: ["videos"],
          personal: [],
          progress: { ...baseProgress, kind: "videos" },
          pausing: true,
        },
        "pausing",
      ),
    ).toBe("videos");

    expect(
      poseOf(
        {
          step: "copying",
          phone,
          folder: "/backup",
          kinds: ["videos"],
          personal: [],
          progress: null,
          pausing: true,
        },
        "pausing",
      ),
    ).toBe("looking");

    expect(poseOf(connectState(), "toolNeeded")).toBe(TALK.toolNeeded.pose);
    expect(poseOf({ step: "scanning", phone }, "connected")).toBe("connected");
  });
});

describe("useJustConnected", () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows the moment again when a second scan starts", () => {
    vi.useFakeTimers();
    const first: FlowState = { step: "scanning", phone };
    const second: FlowState = { step: "scanning", phone };
    const { result, rerender } = renderHook(
      ({ state }: { state: FlowState }) => useJustConnected(state),
      { initialProps: { state: first } },
    );
    expect(result.current).toBe(true);
    act(() => {
      vi.advanceTimersByTime(JUST_CONNECTED_MS);
    });
    expect(result.current).toBe(false);

    rerender({ state: second });
    expect(result.current).toBe(true);
  });
});
