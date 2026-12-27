import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { Problem } from "./Problem";

describe("Problem", () => {
  it("shows paused mascot, heading, message, safety note, and actions", () => {
    const onTryAgain = vi.fn<() => void>();
    const onStartOver = vi.fn<() => void>();
    const { container } = render(
      <Problem
        error={{ code: "failed", message: "The backup folder is full." }}
        onTryAgain={onTryAgain}
        onStartOver={onStartOver}
      />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "The backup stopped" }),
    ).toBeTruthy();
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-paused.svg",
    );
    expect(screen.getByRole("alert").textContent).toBe(
      "The backup folder is full.",
    );
    expect(screen.getByText("What was already copied is safe.")).toBeTruthy();
    expect(container.textContent).not.toMatch(/erase|safe to erase|\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);

    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    fireEvent.click(screen.getByRole("button", { name: "Go back to the start" }));
    expect(onTryAgain).toHaveBeenCalledTimes(1);
    expect(onStartOver).toHaveBeenCalledTimes(1);
  });
});
