import { act, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { Bubble } from "./Bubble";

function currentLine(container: HTMLElement): string | null {
  return container.querySelector('[data-current="true"]')?.textContent ?? null;
}

function allLines(container: HTMLElement): string[] {
  return Array.from(container.querySelectorAll("span")).map(
    (el) => el.textContent ?? "",
  );
}

function installMatchMedia(initialMatches: boolean) {
  let matches = initialMatches;
  const listeners = new Set<(event: MediaQueryListEvent) => void>();

  const stub = vi.fn((query: string): MediaQueryList => {
    return {
      get matches() {
        return matches;
      },
      media: query,
      onchange: null,
      addListener: vi.fn(),
      removeListener: vi.fn(),
      addEventListener: vi.fn(
        (_type: string, listener: EventListenerOrEventListenerObject) => {
          if (typeof listener === "function") {
            listeners.add(listener);
          }
        },
      ),
      removeEventListener: vi.fn(
        (_type: string, listener: EventListenerOrEventListenerObject) => {
          if (typeof listener === "function") {
            listeners.delete(listener);
          }
        },
      ),
      dispatchEvent: vi.fn(() => true),
    };
  });

  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: stub,
  });

  return {
    setMatches(next: boolean) {
      matches = next;
      const event = {
        matches: next,
        media: "(prefers-reduced-motion: reduce)",
      } as MediaQueryListEvent;
      for (const listener of listeners) {
        listener(event);
      }
    },
  };
}

describe("Bubble", () => {
  const originalMatchMedia = Object.getOwnPropertyDescriptor(
    window,
    "matchMedia",
  );

  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
    if (originalMatchMedia !== undefined) {
      Object.defineProperty(window, "matchMedia", originalMatchMedia);
    } else {
      Reflect.deleteProperty(window, "matchMedia");
    }
  });

  it("shows the first line at once, steps every 7,000 ms, goes round, keeps all lines in DOM, and is aria-hidden", () => {
    const lines = ["First line", "Second line", "Third line"];
    const { container } = render(
      <Bubble stage="looking" lines={lines} tail="left" />,
    );

    const root = container.firstElementChild;
    expect(root?.getAttribute("aria-hidden")).toBe("true");
    expect(allLines(container)).toEqual(lines);
    expect(currentLine(container)).toBe("First line");

    act(() => {
      vi.advanceTimersByTime(6999);
    });
    expect(currentLine(container)).toBe("First line");

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(currentLine(container)).toBe("Second line");

    act(() => {
      vi.advanceTimersByTime(7000);
    });
    expect(currentLine(container)).toBe("Third line");

    act(() => {
      vi.advanceTimersByTime(7000);
    });
    expect(currentLine(container)).toBe("First line");
    expect(allLines(container)).toEqual(lines);
  });

  it("resets to the first line with a fresh 7 seconds when the stage changes", () => {
    const { container, rerender } = render(
      <Bubble stage="looking" lines={["L1", "L2", "L3"]} tail="left" />,
    );

    act(() => {
      vi.advanceTimersByTime(7000);
    });
    expect(currentLine(container)).toBe("L2");

    act(() => {
      vi.advanceTimersByTime(4000);
    });
    expect(currentLine(container)).toBe("L2");

    rerender(<Bubble stage="photos" lines={["P1", "P2"]} tail="down" />);
    expect(currentLine(container)).toBe("P1");

    act(() => {
      vi.advanceTimersByTime(6999);
    });
    expect(currentLine(container)).toBe("P1");

    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(currentLine(container)).toBe("P2");
  });

  it("stays on the first line under Reduce Motion and when switched on while running", () => {
    const media = installMatchMedia(true);
    const { container, unmount } = render(
      <Bubble stage="looking" lines={["L1", "L2", "L3"]} tail="left" />,
    );

    expect(currentLine(container)).toBe("L1");
    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(currentLine(container)).toBe("L1");
    unmount();

    media.setMatches(false);
    const live = render(
      <Bubble stage="looking" lines={["L1", "L2", "L3"]} tail="left" />,
    );
    expect(currentLine(live.container)).toBe("L1");

    act(() => {
      vi.advanceTimersByTime(7000);
    });
    expect(currentLine(live.container)).toBe("L2");

    act(() => {
      media.setMatches(true);
    });
    expect(currentLine(live.container)).toBe("L1");

    act(() => {
      vi.advanceTimersByTime(60_000);
    });
    expect(currentLine(live.container)).toBe("L1");
  });

  it("tolerates missing window.matchMedia", () => {
    Reflect.deleteProperty(window, "matchMedia");
    const { container } = render(
      <Bubble stage="noPhone" lines={["One", "Two"]} tail="left" />,
    );
    expect(currentLine(container)).toBe("One");
    act(() => {
      vi.advanceTimersByTime(7000);
    });
    expect(currentLine(container)).toBe("Two");
  });
});
