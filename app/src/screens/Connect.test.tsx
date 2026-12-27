import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import type { Talk } from "../talk";
import { TALK, talkLines } from "../words";
import { Connect } from "./Connect";

function makeTalk(
  stage: Talk["stage"],
  model: string | null = "Pixel 8",
): Talk {
  const entry = TALK[stage];
  return {
    stage,
    pose: entry.pose === "keep" ? "looking" : entry.pose,
    lines: talkLines(stage, { model, files: 0 }),
  };
}

function connectHandlers() {
  return {
    onChoosePhone: vi.fn<(serial: string) => void>(),
    onDownloadTool: vi.fn<() => void>(),
    onStopDownload: vi.fn<() => void>(),
    onTryAgain: vi.fn<() => void>(),
  };
}

describe("Connect", () => {
  it("shows waiting text when status is null", () => {
    render(
      <Connect
        step="connect"
        status={null}
        error={null}
        download={null}
        talk={makeTalk("starting")}
        {...connectHandlers()}
      />,
    );

    expect(
      screen.getByRole("heading", { level: 1, name: "Connect your phone" }),
    ).toBeTruthy();
    expect(screen.getByText("Looking for a phone")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("shows ordered USB debugging steps when no phone is connected", () => {
    render(
      <Connect
        step="connect"
        status={{ state: "noPhone" }}
        error={null}
        download={null}
        talk={makeTalk("noPhone")}
        {...connectHandlers()}
      />,
    );

    const items = screen.getAllByRole("listitem");
    expect(items.length).toBe(5);
    expect(
      screen.getByText("Menu names differ a little between phones."),
    ).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("shows unauthorized and offline guidance", () => {
    const { rerender, container } = render(
      <Connect
        step="connect"
        status={{ state: "unauthorized" }}
        error={null}
        download={null}
        talk={makeTalk("allow")}
        {...connectHandlers()}
      />,
    );
    expect(
      screen.getByRole("heading", { level: 1, name: "Tap Allow on your phone" }),
    ).toBeTruthy();
    expect(
      screen.getByText(
        "Unlock the phone and tap Allow, so this computer can read it.",
      ),
    ).toBeTruthy();
    expect(container.textContent).not.toMatch(/connector/i);

    rerender(
      <Connect
        step="connect"
        status={{ state: "offline" }}
        error={null}
        download={null}
        talk={makeTalk("offline")}
        {...connectHandlers()}
      />,
    );
    expect(
      screen.getByText("Unplug the cable and plug it in again"),
    ).toBeTruthy();
  });

  it("disambiguates duplicate models with the last four serial characters and disables unready phones", () => {
    const handlers = connectHandlers();
    render(
      <Connect
        step="connect"
        status={{
          state: "several",
          phones: [
            { serial: "AAAA1111", model: "Pixel 8", ready: true },
            { serial: "BBBB2222", model: "Pixel 8", ready: false },
            { serial: "CCCC3333", model: "Galaxy S24", ready: true },
          ],
        }}
        error={null}
        download={null}
        talk={makeTalk("several")}
        {...handlers}
      />,
    );

    const first = screen.getByRole("button", { name: "Pixel 8 (1111)" });
    const second = screen.getByRole("button", {
      name: /Pixel 8 \(2222\).*Unlock it and tap Allow/,
    });
    const third = screen.getByRole("button", { name: "Galaxy S24" });

    expect(first.hasAttribute("disabled")).toBe(false);
    expect(second.hasAttribute("disabled")).toBe(true);
    expect(third.hasAttribute("disabled")).toBe(false);

    fireEvent.click(first);
    expect(handlers.onChoosePhone).toHaveBeenCalledWith("AAAA1111");
  });

  it("offers to download Google's tool without a guessed size and handles progress and stop", () => {
    const handlers = connectHandlers();
    const { rerender, container } = render(
      <Connect
        step="connect"
        status={{ state: "noTool" }}
        error={null}
        download={null}
        talk={makeTalk("toolNeeded")}
        {...handlers}
      />,
    );

    expect(
      screen.getByText(
        "Moota needs a small free tool from Google to read your phone.",
      ),
    ).toBeTruthy();
    expect(container.textContent).not.toMatch(/connector|\bMB\b|\bGB\b|\bKB\b/i);
    fireEvent.click(screen.getByRole("button", { name: "Download from Google" }));
    expect(handlers.onDownloadTool).toHaveBeenCalledTimes(1);

    rerender(
      <Connect
        step="connect"
        status={{ state: "noTool" }}
        error={null}
        download={{ doneBytes: 512, totalBytes: null }}
        talk={makeTalk("fetchingTool")}
        {...handlers}
      />,
    );

    const unknownBar = screen.getByRole("progressbar", {
      name: "Downloading Google's tool",
    });
    expect(unknownBar.hasAttribute("aria-valuenow")).toBe(false);
    expect(screen.queryByText(/%/)).toBeNull();
    expect(container.textContent).not.toMatch(/connector/i);

    rerender(
      <Connect
        step="connect"
        status={{ state: "noTool" }}
        error={null}
        download={{ doneBytes: 500_000, totalBytes: 1_000_000 }}
        talk={makeTalk("fetchingTool")}
        {...handlers}
      />,
    );

    expect(
      screen
        .getByRole("progressbar", { name: "Downloading Google's tool" })
        .getAttribute("aria-valuenow"),
    ).toBe("50");
    fireEvent.click(screen.getByRole("button", { name: "Stop" }));
    expect(handlers.onStopDownload).toHaveBeenCalledTimes(1);
  });

  it("hides Looking for a phone when status is null and there is an error", () => {
    const handlers = connectHandlers();
    render(
      <Connect
        step="connect"
        status={null}
        error={{
          code: "failed",
          during: "status",
          message: "Could not start phone lookup.",
        }}
        download={null}
        talk={makeTalk("connectProblem")}
        {...handlers}
      />,
    );

    expect(screen.queryByText("Looking for a phone")).toBeNull();
    expect(screen.getByRole("alert").textContent).toBe(
      "Moota could not check for your phone.",
    );
    expect(screen.getByText("Could not start phone lookup.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(handlers.onTryAgain).toHaveBeenCalledTimes(1);
  });

  it("shows errors with Try again and renders the scanning step with no button", () => {
    const handlers = connectHandlers();
    const { rerender } = render(
      <Connect
        step="connect"
        status={{ state: "ready", phone: { serial: "S1", model: "Pixel 8" } }}
        error={{
          code: "failed",
          during: "scan",
          message: "Could not reach the phone.",
        }}
        download={null}
        talk={makeTalk("scanProblem")}
        {...handlers}
      />,
    );

    expect(screen.getByRole("alert").textContent).toBe(
      "Moota could not finish looking through your phone.",
    );
    expect(screen.getByText("Could not reach the phone.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(handlers.onTryAgain).toHaveBeenCalledTimes(1);

    rerender(
      <Connect
        step="scanning"
        phone={{ serial: "S1", model: "Pixel 8" }}
        talk={makeTalk("looking")}
      />,
    );
    expect(
      screen.getByRole("heading", {
        level: 1,
        name: "Looking through your phone",
      }),
    ).toBeTruthy();
    expect(screen.getByText("Pixel 8")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("never uses forbidden words or erase", () => {
    const { container } = render(
      <Connect
        step="connect"
        status={{ state: "noTool" }}
        error={null}
        download={null}
        talk={makeTalk("toolNeeded")}
        {...connectHandlers()}
      />,
    );
    expect(container.textContent).not.toMatch(/connector|erase|safe to erase|\badb\b|\bserial\b|\bsha\b|\bsync\b|\bscan\b|\bapi\b/i);
  });
});
