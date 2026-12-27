import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { BackupReport } from "../api";
import { Finished } from "./Finished";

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

describe("Finished", () => {
  it("shows the done mascot and clean heading when everything was copied", () => {
    const onStartOver = vi.fn<() => void>();
    const { container } = render(
      <Finished report={cleanReport()} onStartOver={onStartOver} />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Your files are backed up" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-done.svg",
    );
    expect(screen.getByText(/7 files copied and checked/)).toBeTruthy();
    expect(screen.getByText("3 files already there")).toBeTruthy();
    expect(screen.getByText("/Users/me/Moota/Pixel 8")).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
    expect(container.textContent).not.toMatch(/\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);

    fireEvent.click(screen.getByRole("button", { name: "Back up again" }));
    expect(onStartOver).toHaveBeenCalledTimes(1);
  });

  it("is not clean when any file failed", () => {
    const report: BackupReport = {
      ...cleanReport(),
      failed: [{ path: "Internal/DCIM/bad.jpg", reason: "Refused" }],
    };
    const { container } = render(
      <Finished report={report} onStartOver={vi.fn<() => void>()} />,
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
    expect(screen.getByText(/Refused/)).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("is not clean when a place was kept private by Android and strips find wrapper", () => {
    const report: BackupReport = {
      ...cleanReport(),
      refused: ["find: /storage/emulated/0/Android/data: Permission denied"],
    };
    const { container } = render(
      <Finished report={report} onStartOver={vi.fn<() => void>()} />,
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
      <Finished report={report} onStartOver={vi.fn<() => void>()} />,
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
      <Finished report={report} onStartOver={vi.fn<() => void>()} />,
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
    render(<Finished report={report} onStartOver={vi.fn<() => void>()} />);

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

  it("does not claim backed up when finished is false and tells how to carry on", () => {
    const report: BackupReport = {
      ...cleanReport(),
      finished: false,
    };
    const { container } = render(
      <Finished report={report} onStartOver={vi.fn<() => void>()} />,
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
    expect(
      screen.queryByRole("heading", { name: "Your files are backed up" }),
    ).toBeNull();
    expect(container.textContent).not.toMatch(/backed up/i);
    expect(container.textContent).not.toMatch(/erase|safe to erase/i);
  });

  it("caps long lists at 50 items and formats remainder with thousands separators", () => {
    const refused = Array.from(
      { length: 51 },
      (_, index) => `find: /storage/emulated/0/p/${index + 1}: Permission denied`,
    );
    const { rerender } = render(
      <Finished
        report={{ ...cleanReport(), refused }}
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
    rerender(
      <Finished
        report={{ ...cleanReport(), refused: manyRefused }}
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
