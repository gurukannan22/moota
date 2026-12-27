import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Talk } from "../talk";
import { TALK } from "../words";
import { Problem } from "./Problem";

const problemTalk: Talk = {
  stage: "backupProblem",
  pose: "oops",
  lines: TALK.backupProblem.lines,
};

describe("Problem", () => {
  it("shows oops mascot, heading, plain sentence with details, safety note, and actions", () => {
    const onTryAgain = vi.fn<() => void>();
    const onStartOver = vi.fn<() => void>();
    const { container } = render(
      <Problem
        error={{ code: "failed", message: "The backup folder is full." }}
        talk={problemTalk}
        onTryAgain={onTryAgain}
        onStartOver={onStartOver}
      />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "The backup stopped" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-oops.svg",
    );
    expect(screen.getByRole("alert").textContent).toBe(
      "The backup could not carry on.",
    );
    expect(screen.getByText("Show details")).toBeTruthy();
    expect(screen.getByText("The backup folder is full.")).toBeTruthy();
    expect(screen.getByText("Files already in the backup will not be copied again.")).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase|\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    fireEvent.click(screen.getByRole("button", { name: "Go back to the start" }));
    expect(onTryAgain).toHaveBeenCalledTimes(1);
    expect(onStartOver).toHaveBeenCalledTimes(1);
  });
});
