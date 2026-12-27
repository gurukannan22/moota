import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { BackupReport } from "../api";
import { poseOf, stageOf, type Talk } from "../talk";
import { talkLines } from "../words";
import { Finished } from "./Finished";

function talkFor(report: BackupReport): Talk {
  const state = {
    step: "finished" as const,
    phone: { serial: "S1", model: "Pixel 8" },
    report,
  };
  const stage = stageOf(state, false);
  return {
    stage,
    pose: poseOf(state, stage),
    lines: talkLines(stage, { model: "Pixel 8", files: 0 }),
  };
}

function cleanReport(): BackupReport {
  return {
    finished: true,
    found: 10,
    copied: 7,
    copiedBytes: 3_500_000,
    alreadyHad: 3,
    kinds: ["photos", "videos"],
    leftOut: [],
    failed: [],
    refused: [],
    skipped: [],
    folder: "/Users/me/Moota/Pixel 8",
  };
}

function createDeferred<T>() {
  let resolveFn: (value: T) => void = () => {
    throw new Error("Deferred not initialized");
  };
  const promise = new Promise<T>((resolve) => {
    resolveFn = resolve;
  });
  return { promise, resolve: resolveFn };
}

function okOpen() {
  return vi.fn<() => Promise<string | null>>(() => Promise.resolve(null));
}

describe("Finished", () => {
  it("shows done mascot, Open backup folder first, and omits zero counts", () => {
    const onOpenFolder = okOpen();
    const onStartOver = vi.fn<() => void>();
    const doneReport = { ...cleanReport(), alreadyHad: 0 };
    const { container } = render(
      <Finished
        report={doneReport}
        talk={talkFor(doneReport)}
        onOpenFolder={onOpenFolder}
        onStartOver={onStartOver}
      />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Your files are backed up" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-done.svg",
    );
    expect(screen.getByText(/7 files copied and checked/)).toBeTruthy();
    expect(screen.queryByText(/already there/)).toBeNull();
    expect(screen.getByText("/Users/me/Moota/Pixel 8")).toBeTruthy();
    expect(container.textContent).not.toMatch(/connector|erase|safe to erase/i);
    expect(container.textContent).not.toMatch(/\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);

    const buttons = screen.getAllByRole("button").map((btn) => btn.textContent);
    expect(buttons).toEqual(["Open backup folder", "Back up again"]);

    fireEvent.click(screen.getByRole("button", { name: "Open backup folder" }));
    expect(onOpenFolder).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Back up again" }));
    expect(onStartOver).toHaveBeenCalledTimes(1);
  });

  it("shows Nothing new to copy only when finished cleanly with existing files", () => {
    const nothingNewReport: BackupReport = {
      ...cleanReport(),
      copied: 0,
      copiedBytes: 0,
      alreadyHad: 199,
    };
    const { rerender } = render(
      <Finished
        report={nothingNewReport}
        talk={talkFor(nothingNewReport)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(screen.getByText("Nothing new to copy")).toBeTruthy();
    expect(screen.queryByText("No new files were copied")).toBeNull();
    expect(screen.getByText("199 files already there")).toBeTruthy();
    expect(screen.queryByText(/copied and checked/)).toBeNull();

    const notNothingNewCases: BackupReport[] = [
      { ...nothingNewReport, finished: false },
      {
        ...nothingNewReport,
        failed: [{ path: "Internal/a.jpg", reason: "Read error" }],
      },
      {
        ...nothingNewReport,
        skipped: ["SD card (/storage/1234-5678): I/O error"],
      },
      { ...nothingNewReport, alreadyHad: 0 },
    ];
    for (const report of notNothingNewCases) {
      rerender(
        <Finished
          report={report}
          talk={talkFor(report)}
          onOpenFolder={okOpen()}
          onStartOver={vi.fn<() => void>()}
        />,
      );
      expect(screen.getByText("No new files were copied")).toBeTruthy();
      expect(screen.queryByText("Nothing new to copy")).toBeNull();
    }
  });

  it("disables Open backup folder while running, shows errors, and clears them on retry", async () => {
    const first = createDeferred<string | null>();
    const onOpenFolder = vi
      .fn<() => Promise<string | null>>()
      .mockReturnValueOnce(first.promise)
      .mockResolvedValueOnce(null);

    render(
      <Finished
        report={cleanReport()}
        talk={talkFor(cleanReport())}
        onOpenFolder={onOpenFolder}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    const button = screen.getByRole("button", { name: "Open backup folder" });
    fireEvent.click(button);
    expect(button.hasAttribute("disabled")).toBe(true);

    act(() => {
      first.resolve("The backup folder is not there any more.");
    });

    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(
      screen.getByText("The backup folder is not there any more."),
    ).toBeTruthy();
    expect(button.hasAttribute("disabled")).toBe(false);

    fireEvent.click(button);
    await waitFor(() => {
      expect(screen.queryByRole("alert")).toBeNull();
    });
    expect(onOpenFolder).toHaveBeenCalledTimes(2);
  });

  it("shows failed path and friendly reason on separate lines with no dash, and places the notice before lists", () => {
    const report: BackupReport = {
      ...cleanReport(),
      failed: [
        { path: "Internal/DCIM/bad.jpg", reason: "Permission denied" },
        { path: "Internal/DCIM/other.jpg", reason: "Read error" },
      ],
    };
    const { container } = render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(
      screen.queryByRole("heading", { name: "Your files are backed up" }),
    ).toBeNull();
    expect(
      screen.getByRole("heading", {
        level: 1,
        name: "Backed up, except for some files",
      }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-ready.svg",
    );
    expect(screen.getByText("Internal/DCIM/bad.jpg")).toBeTruthy();
    expect(
      screen.getByText("Android would not let Moota read it"),
    ).toBeTruthy();
    expect(screen.getByText("Read error")).toBeTruthy();
    expect(screen.queryByText(/—/)).toBeNull();

    const notice = screen.getByText(/This backup does not include messages/);
    const failedHeading = screen.getByRole("heading", {
      level: 2,
      name: "Could not copy (2 files)",
    });
    expect(
      Boolean(
        notice.compareDocumentPosition(failedHeading) &
          Node.DOCUMENT_POSITION_FOLLOWING,
      ),
    ).toBe(true);
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("is not clean when a place was kept private by Android and strips find wrapper", () => {
    const report: BackupReport = {
      ...cleanReport(),
      refused: ["find: /storage/emulated/0/Android/data: Permission denied"],
    };
    const { container } = render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(
      screen.queryByRole("heading", { name: "Your files are backed up" }),
    ).toBeNull();
    expect(screen.getByText("Kept private by Android (1 place)")).toBeTruthy();
    expect(screen.getByText("/storage/emulated/0/Android/data")).toBeTruthy();
    expect(screen.queryByText(/find:/)).toBeNull();
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("is not clean when storage could not be read", () => {
    const report: BackupReport = {
      ...cleanReport(),
      skipped: ["SD card (/storage/1234-5678): Permission denied"],
    };
    const { container } = render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(
      screen.queryByRole("heading", { name: "Your files are backed up" }),
    ).toBeNull();
    expect(screen.getByText("Storage Moota could not read (1)")).toBeTruthy();
    expect(
      screen.getByText("SD card (/storage/1234-5678): Permission denied"),
    ).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("is not clean when kinds were left out", () => {
    const report: BackupReport = {
      ...cleanReport(),
      leftOut: [{ kind: "videos", files: 4, bytes: 12_000_000 }],
    };
    const { container } = render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(
      screen.queryByRole("heading", { name: "Your files are backed up" }),
    ).toBeNull();
    expect(screen.getByText(/You left these out/)).toBeTruthy();
    expect(screen.getByText(/Videos: 4 files/)).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("orders groups worst first: skipped, failed, refused, left out", () => {
    const report: BackupReport = {
      ...cleanReport(),
      leftOut: [{ kind: "videos", files: 1, bytes: 10 }],
      refused: ["find: /storage/emulated/0/Android/data: Permission denied"],
      failed: [{ path: "Internal/a.jpg", reason: "Refused" }],
      skipped: ["SD card (/storage/1234-5678): I/O error"],
    };
    render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    const titles = screen
      .getAllByRole("heading", { level: 2 })
      .map((heading) => heading.textContent);
    expect(titles).toEqual([
      "Storage Moota could not read (1)",
      "Could not copy (1 file)",
      "Kept private by Android (1 place)",
      "You left these out (1 kind)",
    ]);
  });

  it("puts Back up again first when finished is false and does not claim backed up", () => {
    const report: BackupReport = {
      ...cleanReport(),
      finished: false,
    };
    const { container } = render(
      <Finished
        report={report}
        talk={talkFor(report)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(
      screen.getByRole("heading", {
        level: 1,
        name: "The backup did not finish",
      }),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Back up again to carry on. Files already copied will not be copied twice.",
      ),
    ).toBeTruthy();
    const buttons = screen.getAllByRole("button").map((btn) => btn.textContent);
    expect(buttons).toEqual(["Back up again", "Open backup folder"]);
    expect(container.textContent).not.toMatch(/backed up/i);
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("caps long lists at 50 items and formats remainder with thousands separators", () => {
    const refused = Array.from(
      { length: 51 },
      (_, index) => `find: /storage/emulated/0/p/${index + 1}: Permission denied`,
    );
    const refusedReport = { ...cleanReport(), refused };
    const { rerender } = render(
      <Finished
        report={refusedReport}
        talk={talkFor(refusedReport)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );

    expect(screen.getByText("Kept private by Android (51 places)")).toBeTruthy();
    expect(screen.getAllByRole("listitem").length).toBe(50);
    expect(screen.getByText("and 1 more")).toBeTruthy();

    const manyRefused = Array.from(
      { length: 1051 },
      (_, index) => `find: /storage/emulated/0/p/${index + 1}: Permission denied`,
    );
    const manyRefusedReport = { ...cleanReport(), refused: manyRefused };
    rerender(
      <Finished
        report={manyRefusedReport}
        talk={talkFor(manyRefusedReport)}
        onOpenFolder={okOpen()}
        onStartOver={vi.fn<() => void>()}
      />,
    );
    expect(
      screen.getByText("Kept private by Android (1,051 places)"),
    ).toBeTruthy();
    expect(screen.getAllByRole("listitem").length).toBe(50);
    expect(screen.getByText("and 1,001 more")).toBeTruthy();
  });
});
