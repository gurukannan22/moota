import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Progress } from "../api";
import { poseOf, stageOf, type Talk } from "../talk";
import { talkLines } from "../words";
import { Copying, type CopyingState } from "./Copying";

function talkFor(state: CopyingState): Talk {
  const stage = stageOf(state, false);
  return {
    stage,
    pose: poseOf(state, stage),
    lines: talkLines(stage, { model: null, files: 0 }),
  };
}

const sampleProgress: Progress = {
  kind: "music",
  doneFiles: 5,
  totalFiles: 10,
  doneBytes: 5_000_000,
  totalBytes: 10_000_000,
  secondsLeft: 120,
};

function handlers() {
  return {
    onPause: vi.fn<() => void>(),
    onResume: vi.fn<() => void>(),
    onStartOver: vi.fn<() => void>(),
  };
}

describe("Copying", () => {
  it("shows Getting ready and an empty progressbar before the first event", () => {
    const state: CopyingState = {
      step: "copying",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: null,
      pausing: false,
    };
    const { container } = render(
      <Copying state={state} talk={talkFor(state)} {...handlers()} />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Getting ready" }),
    ).toBeTruthy();
    const bar = screen.getByRole("progressbar", { name: "Getting ready" });
    expect(bar.hasAttribute("aria-valuenow")).toBe(false);
    expect(bar.childElementCount).toBe(0);
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-looking.svg",
    );
  });

  it("shows the kind heading, mascot, progress counts, scaleX bar, time left, and Pause button", () => {
    const cb = handlers();
    const musicState: CopyingState = {
      step: "copying",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: {
        ...sampleProgress,
        doneFiles: 41_000,
        totalFiles: 58_387,
      },
      pausing: false,
    };
    const { container, rerender } = render(
      <Copying state={musicState} talk={talkFor(musicState)} {...cb} />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Copying songs" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-music.svg",
    );
    const bar = screen.getByRole("progressbar", { name: "Copying songs" });
    expect(bar.getAttribute("aria-valuenow")).toBe("50");
    expect((bar.firstElementChild as HTMLElement | null)?.style.transform).toBe(
      "scaleX(0.5)",
    );
    expect(screen.getByText(/41,000 of 58,387 files/)).toBeTruthy();
    expect(screen.getByText("50%")).toBeTruthy();
    expect(screen.getByText("About 2 minutes left")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    expect(cb.onPause).toHaveBeenCalledTimes(1);

    const pausingState: CopyingState = {
      step: "copying",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: {
        ...sampleProgress,
        doneFiles: 1,
        totalFiles: 1,
      },
      pausing: true,
    };
    rerender(
      <Copying state={pausingState} talk={talkFor(pausingState)} {...cb} />,
    );
    expect(screen.getByText(/1 of 1 file/)).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Pausing" }).hasAttribute("disabled"),
    ).toBe(true);
  });

  it("renders paused state with Carry on and Go back to the start", () => {
    const cb = handlers();
    const pausedState: CopyingState = {
      step: "paused",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: sampleProgress,
    };
    const { container } = render(
      <Copying state={pausedState} talk={talkFor(pausedState)} {...cb} />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Paused" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-paused.svg",
    );
    expect(screen.getByText("5 of 10 files done")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Carry on" }));
    fireEvent.click(screen.getByRole("button", { name: "Go back to the start" }));
    expect(cb.onResume).toHaveBeenCalledTimes(1);
    expect(cb.onStartOver).toHaveBeenCalledTimes(1);
  });

  it("renders unplugged state and updates wording for unauthorized and offline", () => {
    const cb = handlers();
    const unpluggedState: CopyingState = {
      step: "unplugged",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: sampleProgress,
      status: null,
    };
    const { container, rerender } = render(
      <Copying state={unpluggedState} talk={talkFor(unpluggedState)} {...cb} />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "The cable came out" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-unplugged.svg",
    );
    expect(screen.getByText("Plug it back in and it carries on")).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "Go back to the start" }),
    ).toBeTruthy();

    const allowState: CopyingState = {
      step: "unplugged",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: sampleProgress,
      status: { state: "unauthorized" },
    };
    rerender(
      <Copying state={allowState} talk={talkFor(allowState)} {...cb} />,
    );
    expect(
      screen.getByRole("heading", { level: 1, name: "Tap Allow on your phone" }),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Unlock the phone and tap Allow, so this computer can read it.",
      ),
    ).toBeTruthy();

    const offlineState: CopyingState = {
      step: "unplugged",
      phone: { serial: "S1", model: "Pixel 8" },
      folder: "/backup",
      kinds: ["music"],
      progress: sampleProgress,
      status: { state: "offline" },
    };
    rerender(
      <Copying state={offlineState} talk={talkFor(offlineState)} {...cb} />,
    );
    expect(
      screen.getByRole("heading", { level: 1, name: "The cable came out" }),
    ).toBeTruthy();
    expect(
      screen.getByText("Unplug the cable and plug it in again"),
    ).toBeTruthy();
    expect(container.textContent).not.toMatch(/connector|erase|safe to erase|\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);
  });
});
