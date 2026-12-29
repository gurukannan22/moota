import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { BackupReport } from "../api";
import { poseOf, stageOf, type Talk } from "../talk";
import { talkLines } from "../words";
import { Finished, finishedHeading } from "./Finished";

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
    personal: [
      { kind: "messages", saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "contacts", saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "calls", saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "calendar", saved: 0, attachments: 0, refused: null, problems: [] },
    ],
    personalLeftOut: [],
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
    const fileIssue = { ...nothingNewReport, failed: [{ path: "Internal/a.jpg", reason: "Read error" }] };
    expect(finishedHeading(fileIssue)).toBe("Backed up, except for some files");
  });

  it("summarizes saved personal lists, including empty lists and attachments", () => {
    const report = {
      ...cleanReport(),
      personal: [
        { kind: "messages" as const, saved: 1204, attachments: 36, refused: null, problems: [] },
        { kind: "contacts" as const, saved: 0, attachments: 0, refused: null, problems: [] },
        { kind: "calls" as const, saved: 12, attachments: 0, refused: null, problems: [] },
        { kind: "calendar" as const, saved: 3, attachments: 0, refused: null, problems: [] },
      ],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("1,204 messages saved, with 36 pictures and other attachments")).toBeTruthy();
    expect(screen.getByText("No contacts found")).toBeTruthy();
    expect(screen.getByText("12 calls saved")).toBeTruthy();
    expect(screen.getByText("3 calendar events saved")).toBeTruthy();
    expect(screen.getByText(/Drafts and picture messages never downloaded/)).toBeTruthy();
  });

  it("names refused and left out lists without calling them saved or zero", () => {
    const report = {
      ...cleanReport(),
      personal: [
        { kind: "messages" as const, saved: null, attachments: 0, refused: "blocked", problems: [] },
        { kind: "calendar" as const, saved: null, attachments: 0, refused: "blocked", problems: [] },
      ],
      personalLeftOut: ["contacts" as const, "calls" as const],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("Moota could not read your messages. They are not in this backup.")).toBeTruthy();
    expect(screen.getByText("Moota could not read your calendar. It is not in this backup.")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "You left these out" })).toBeTruthy();
    expect(screen.getByText(/This backup does not include messages, contacts, call history and calendar\./)).toBeTruthy();
    expect(screen.queryByText(/0 messages saved/)).toBeNull();
    expect(talkFor(report).stage).toBe("someLeft");
  });

  it("names every unread personal list with the right pronoun", () => {
    const report = {
      ...cleanReport(),
      personal: (["messages", "contacts", "calls", "calendar"] as const).map((kind) => ({
        kind,
        saved: null,
        attachments: 0,
        refused: null,
        problems: [],
      })),
      personalLeftOut: [],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("Moota could not read your messages. They are not in this backup.")).toBeTruthy();
    expect(screen.getByText("Moota could not read your contacts. They are not in this backup.")).toBeTruthy();
    expect(screen.getByText("Moota could not read your call history. It is not in this backup.")).toBeTruthy();
    expect(screen.getByText("Moota could not read your calendar. It is not in this backup.")).toBeTruthy();
  });

  it("puts personal problems in their own group and avoids a cheerful stage", () => {
    const report = {
      ...cleanReport(),
      personal: cleanReport().personal.map((item) => item.kind === "calendar"
        ? { ...item, saved: 2, problems: ["One event was left out."] }
        : item),
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByRole("heading", { name: "Problems saving calendar" })).toBeTruthy();
    expect(screen.getByText("One event was left out.")).toBeTruthy();
    expect(talkFor(report).stage).toBe("someLeft");
    expect(screen.getByRole("heading", { name: "Backed up, except for some things" })).toBeTruthy();
  });

  it("names a personal list missing when the run never reached or left it out", () => {
    const report = { ...cleanReport(), personal: cleanReport().personal.filter((item) => item.kind !== "contacts") };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText(/This backup does not include contacts\. Data kept/)).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Backed up, except for some things" })).toBeTruthy();
    expect(talkFor(report).stage).toBe("someLeft");
    expect(screen.getByText(/Data kept inside apps/)).toBeTruthy();
    expect(screen.queryByText(/Drafts and picture messages never downloaded/)).toBeNull();
  });

  it("joins missing personal list names as a sentence", () => {
    const report = {
      ...cleanReport(),
      personal: [{ kind: "calendar" as const, saved: 0, attachments: 0, refused: null, problems: [] }],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText(/This backup does not include messages, contacts and call history\./)).toBeTruthy();
  });

  it("uses singular counts and joins the notice with one space", () => {
    const report = {
      ...cleanReport(),
      personal: [
        { kind: "messages" as const, saved: 1, attachments: 1, refused: null, problems: [] },
        { kind: "contacts" as const, saved: 1, attachments: 0, refused: null, problems: [] },
        { kind: "calls" as const, saved: 1, attachments: 0, refused: null, problems: [] },
        { kind: "calendar" as const, saved: 1, attachments: 0, refused: null, problems: [] },
      ],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("1 message saved, with 1 picture or other attachment")).toBeTruthy();
    expect(screen.getByText("1 contact saved")).toBeTruthy();
    expect(screen.getByText("1 call saved")).toBeTruthy();
    expect(screen.getByText("1 calendar event saved")).toBeTruthy();
    expect(screen.getByText("Data kept inside apps, such as WhatsApp chats Android does not share, is not included. Drafts and picture messages never downloaded are not included. Keep the phone as it is until you have moved what is missing.")).toBeTruthy();
  });

  it("shows an empty saved list as found, not as zero saved", () => {
    const report = { ...cleanReport(), personal: [
      { kind: "messages" as const, saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "contacts" as const, saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "calls" as const, saved: 0, attachments: 0, refused: null, problems: [] },
      { kind: "calendar" as const, saved: 0, attachments: 0, refused: null, problems: [] },
    ] };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("No messages found")).toBeTruthy();
    expect(screen.getByText("No contacts found")).toBeTruthy();
    expect(screen.getByText("No calls found")).toBeTruthy();
    expect(screen.getByText("No calendar events found")).toBeTruthy();
    expect(screen.queryByText(/0 (messages|contacts|calls|calendar events) saved/)).toBeNull();
  });

  it("does not hide a newly saved personal list behind Nothing new to copy", () => {
    const report = {
      ...cleanReport(),
      copied: 0,
      copiedBytes: 0,
      alreadyHad: 12,
      personal: [
        { kind: "messages" as const, saved: 2, attachments: 0, refused: null, problems: [] },
        ...cleanReport().personal.filter((item) => item.kind !== "messages"),
      ],
    };
    render(<Finished report={report} talk={talkFor(report)} onOpenFolder={okOpen()} onStartOver={vi.fn()} />);
    expect(screen.getByText("2 messages saved")).toBeTruthy();
    expect(screen.queryByText("Nothing new to copy")).toBeNull();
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

    const notice = screen.getByText(/Data kept inside apps/);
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
