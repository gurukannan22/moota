import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Destination, Kind, ScanResult } from "../api";
import type { Talk } from "../talk";
import { TALK, talkLines } from "../words";
import { Ready } from "./Ready";

const readyTalk: Talk = {
  stage: "ready",
  pose: "ready",
  lines: talkLines("ready", { model: "Pixel 8", files: 12 }),
};

const emptyTalk: Talk = {
  stage: "nothingFound",
  pose: "oops",
  lines: TALK.nothingFound.lines,
};

const baseScan: ScanResult = {
  phone: { serial: "S1", model: "Pixel 8" },
  kinds: [
    { kind: "photos", files: 10, bytes: 1_000_000 },
    { kind: "videos", files: 2, bytes: 5_000_000 },
  ],
  files: 12,
  bytes: 6_000_000,
  refused: ["find: /storage/emulated/0/Android/data: Permission denied"],
  skipped: ["SD card (/storage/1234-5678): Permission denied"],
};

const baseDestination: Destination = {
  folder: "/Users/me/Moota/Pixel 8",
  freeBytes: 10_000_000,
  lastBackup: {
    started: 1_700_000_000,
    ended: 1_700_000_120,
    finished: false,
    problems: 0,
  },
};

function readyHandlers() {
  return {
    onToggleKind: vi.fn<(kind: Kind) => void>(),
    onChooseFolder: vi.fn<() => void>(),
    onStartBackup: vi.fn<() => void>(),
  };
}

describe("Ready", () => {
  it("shows model heading, tiles, folder, unfinished last backup, separated refused/skipped notices, and Back up everything", () => {
    const handlers = readyHandlers();
    render(
      <Ready
        phone={baseScan.phone}
        scan={baseScan}
        destination={baseDestination}
        selected={["photos", "videos"]}
        error={null}
        talk={readyTalk}
        {...handlers}
      />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Ready to back up Pixel 8" }),
    ).toBeTruthy();
    expect(screen.getByRole("checkbox", { name: /Photos/ })).toBeTruthy();
    expect(screen.getByText("10 photos")).toBeTruthy();
    expect(screen.getByText("1 MB")).toBeTruthy();
    expect(screen.getByRole("checkbox", { name: /Videos/ })).toBeTruthy();
    expect(screen.getByText("2 videos")).toBeTruthy();
    expect(screen.getByText("5 MB")).toBeTruthy();
    expect(screen.getByText("/Users/me/Moota/Pixel 8")).toBeTruthy();
    expect(screen.getByText(/Last backup:.*did not finish/)).toBeTruthy();

    const skippedNotice = screen.getByRole("status");
    expect(skippedNotice.textContent).toContain(
      "Moota could not read this storage, so it will not be in the backup:",
    );
    expect(skippedNotice.textContent).toContain(
      "SD card (/storage/1234-5678): Permission denied",
    );
    expect(skippedNotice.textContent).toContain(
      "Unplug the phone and plug it in again to try once more.",
    );
    expect(skippedNotice.closest("details")).toBeNull();

    expect(
      screen.getByText("Android keeps 1 place private. It is not included."),
    ).toBeTruthy();
    expect(screen.getByText("/storage/emulated/0/Android/data")).toBeTruthy();
    expect(screen.queryByText(/find:/)).toBeNull();

    fireEvent.click(screen.getByRole("checkbox", { name: /Photos/ }));
    expect(handlers.onToggleKind).toHaveBeenCalledWith("photos");

    fireEvent.click(screen.getByRole("button", { name: "Change folder" }));
    expect(handlers.onChooseFolder).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Back up everything" }));
    expect(handlers.onStartBackup).toHaveBeenCalledTimes(1);
  });

  it("uses plural wording for multiple refused places", () => {
    render(
      <Ready
        phone={baseScan.phone}
        scan={{
          ...baseScan,
          refused: [
            "find: /storage/emulated/0/Android/data: Permission denied",
            "find: /storage/emulated/0/Android/obb: Permission denied",
          ],
          skipped: [],
        }}
        destination={baseDestination}
        selected={["photos", "videos"]}
        error={null}
        talk={readyTalk}
        {...readyHandlers()}
      />,
    );

    expect(
      screen.getByText(
        "Android keeps 2 places private. They are not included.",
      ),
    ).toBeTruthy();
    expect(screen.queryByRole("status")).toBeNull();
  });

  it("uses fallback heading when model is null and switches label when only some kinds are selected", () => {
    render(
      <Ready
        phone={{ serial: "S1", model: null }}
        scan={{ ...baseScan, refused: [], skipped: [] }}
        destination={{ ...baseDestination, lastBackup: null }}
        selected={["photos"]}
        error={null}
        talk={readyTalk}
        {...readyHandlers()}
      />,
    );

    expect(
      screen.getByRole("heading", {
        level: 1,
        name: "Ready to back up your phone",
      }),
    ).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Back up selected" }),
    ).toBeTruthy();
  });

  it("shows empty message and disables main button when no files are found", () => {
    render(
      <Ready
        phone={baseScan.phone}
        scan={{
          ...baseScan,
          kinds: [],
          files: 0,
          bytes: 0,
          refused: [],
          skipped: [],
        }}
        destination={baseDestination}
        selected={[]}
        error={null}
        talk={emptyTalk}
        {...readyHandlers()}
      />,
    );

    const emptyText = screen.getByText(
      "Moota found no files to back up on this phone.",
    );
    expect(
      screen.queryByText("Choose at least one kind of file to back up."),
    ).toBeNull();
    const button = screen.getByRole("button", { name: "Back up selected" });
    expect(button.hasAttribute("disabled")).toBe(true);
    expect(button.getAttribute("aria-describedby")).toBe(emptyText.id);
    expect(screen.queryByRole("checkbox")).toBeNull();
  });

  it("keeps the skipped storage notice visible when no files are found", () => {
    render(
      <Ready
        phone={baseScan.phone}
        scan={{
          ...baseScan,
          kinds: [],
          files: 0,
          bytes: 0,
          refused: [],
          skipped: ["SD card (/storage/1234-5678): I/O error"],
        }}
        destination={baseDestination}
        selected={[]}
        error={null}
        talk={emptyTalk}
        {...readyHandlers()}
      />,
    );

    expect(
      screen.getByText("Moota found no files to back up on this phone."),
    ).toBeTruthy();
    expect(screen.getByRole("status").textContent).toContain(
      "SD card (/storage/1234-5678): I/O error",
    );
  });

  it("warns calmly when there may not be enough free space but leaves the button enabled", () => {
    render(
      <Ready
        phone={baseScan.phone}
        scan={baseScan}
        destination={{ ...baseDestination, freeBytes: 1_000_000 }}
        selected={["photos", "videos"]}
        error={null}
        talk={readyTalk}
        {...readyHandlers()}
      />,
    );

    expect(
      screen.getByText(/There may not be enough free space/i),
    ).toBeTruthy();
    expect(
      screen
        .getByRole("button", { name: "Back up everything" })
        .hasAttribute("disabled"),
    ).toBe(false);
  });

  it("disables the main button and says why when no kind is selected", () => {
    render(
      <Ready
        phone={baseScan.phone}
        scan={baseScan}
        destination={baseDestination}
        selected={[]}
        error={null}
        talk={readyTalk}
        {...readyHandlers()}
      />,
    );

    const button = screen.getByRole("button", { name: "Back up selected" });
    expect(button.hasAttribute("disabled")).toBe(true);
    const reasonId = button.getAttribute("aria-describedby");
    expect(reasonId).not.toBeNull();
    expect(
      screen.getByText("Choose at least one kind of file to back up.").id,
    ).toBe(reasonId);
  });

  it("shows errors and never mentions erase or forbidden words", () => {
    const { container } = render(
      <Ready
        phone={baseScan.phone}
        scan={baseScan}
        destination={baseDestination}
        selected={["photos", "videos"]}
        error={{ code: "badInput", message: "Choose a folder, not a file." }}
        talk={readyTalk}
        {...readyHandlers()}
      />,
    );

    expect(screen.getByRole("alert").textContent).toBe(
      "Choose a folder, not a file.",
    );
    expect(container.textContent).not.toMatch(/erase|safe to erase|\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);
  });
});
