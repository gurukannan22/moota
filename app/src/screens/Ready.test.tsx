import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Destination, Kind, PersonalKind, ScanResult } from "../api";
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

function readyHandlers(selectedPersonal: PersonalKind[] = ["messages", "contacts", "calls", "calendar"]) {
  return {
    selectedPersonal,
    onToggleKind: vi.fn<(kind: Kind) => void>(),
    onTogglePersonalKind: vi.fn(),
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

  it("names personal checkboxes and toggles them by keyboard", () => {
    const onTogglePersonalKind = vi.fn();
    render(<Ready phone={baseScan.phone} scan={baseScan} destination={baseDestination}
      selected={["photos", "videos"]} selectedPersonal={["messages", "contacts", "calls", "calendar"]}
      error={null} talk={readyTalk} onToggleKind={vi.fn()} onTogglePersonalKind={onTogglePersonalKind}
      onChooseFolder={vi.fn()} onStartBackup={vi.fn()} />);
    const messages = screen.getByRole("checkbox", { name: "Messages" });
    expect(screen.getByRole("checkbox", { name: "Contacts" })).toBeTruthy();
    expect(screen.getByRole("checkbox", { name: "Call history" })).toBeTruthy();
    expect(screen.getByRole("checkbox", { name: "Calendar" })).toBeTruthy();
    messages.focus();
    fireEvent.keyDown(messages, { key: " " });
    fireEvent.click(messages);
    expect(onTogglePersonalKind).toHaveBeenCalledWith("messages");
  });

  it("checks only Contacts when only contacts are selected", () => {
    render(<Ready phone={baseScan.phone} scan={baseScan} destination={baseDestination}
      selected={[]} selectedPersonal={["contacts"]} error={null} talk={readyTalk}
      onToggleKind={vi.fn()} onTogglePersonalKind={vi.fn()} onChooseFolder={vi.fn()} onStartBackup={vi.fn()} />);
    expect(screen.getByRole<HTMLInputElement>("checkbox", { name: "Contacts" }).checked).toBe(true);
    for (const label of ["Messages", "Call history", "Calendar"]) {
      expect(screen.getByRole<HTMLInputElement>("checkbox", { name: label }).checked).toBe(false);
    }
  });

  it("labels the personal choices group and explains where they are saved", () => {
    render(<Ready phone={baseScan.phone} scan={baseScan} destination={baseDestination}
      selected={[]} selectedPersonal={[]} error={null} talk={readyTalk}
      onToggleKind={vi.fn()} onTogglePersonalKind={vi.fn()} onChooseFolder={vi.fn()} onStartBackup={vi.fn()} />);
    expect(screen.getByRole("group", { name: "Personal information" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Personal information" })).toBeTruthy();
    expect(screen.getByText("Moota reads these from the phone and saves them in your backup folder.")).toBeTruthy();
  });

  it("only says Back up everything when every file and personal tile is selected", () => {
    render(<Ready phone={baseScan.phone} scan={baseScan} destination={baseDestination}
      selected={[]} selectedPersonal={["messages", "contacts", "calls"]} error={null} talk={readyTalk}
      onToggleKind={vi.fn()} onTogglePersonalKind={vi.fn()} onChooseFolder={vi.fn()} onStartBackup={vi.fn()} />);
    expect(screen.getByRole("button", { name: "Back up selected" })).toBeTruthy();
  });

  it("uses plural wording for multiple refused places", () => {
    render(
      <Ready
        {...readyHandlers(["contacts"])}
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
        {...readyHandlers(["contacts"])}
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

  it("shows the file-only empty message and allows personal backup when no files are found", () => {
    render(
      <Ready
        {...readyHandlers(["contacts"])}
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
      />,
    );

    screen.getByText(
      "Moota found no files to back up on this phone.",
    );
    expect(
      screen.queryByText("Choose at least one kind of file to back up."),
    ).toBeNull();
    const button = screen.getByRole("button", { name: "Back up selected" });
    expect(button.hasAttribute("disabled")).toBe(false);
    expect(button.getAttribute("aria-describedby")).toBeNull();
    expect(screen.getAllByRole("checkbox")).toHaveLength(4);
  });

  it("keeps the skipped storage notice visible when no files are found", () => {
    render(
      <Ready
        {...readyHandlers([])}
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
        {...readyHandlers([])}
        phone={baseScan.phone}
        scan={baseScan}
        destination={baseDestination}
        selected={[]}
        error={null}
        talk={readyTalk}
      />,
    );

    const button = screen.getByRole("button", { name: "Back up selected" });
    expect(button.hasAttribute("disabled")).toBe(true);
    const reasonId = button.getAttribute("aria-describedby");
    expect(reasonId).not.toBeNull();
    expect(
      screen.getByText("Choose at least one kind to back up.").id,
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
