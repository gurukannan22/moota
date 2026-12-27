import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ProgressBar } from "./ProgressBar";

describe("ProgressBar", () => {
  it("renders aria-valuenow and scaleX fill when a value is given", () => {
    render(<ProgressBar label="Downloading Google's tool" value={42} />);
    const bar = screen.getByRole("progressbar", {
      name: "Downloading Google's tool",
    });
    expect(bar.getAttribute("aria-valuemin")).toBe("0");
    expect(bar.getAttribute("aria-valuemax")).toBe("100");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
    const fill = bar.firstElementChild as HTMLElement | null;
    expect(fill?.style.transform).toBe("scaleX(0.42)");
    expect(fill?.style.width).toBe("");
  });

  it("clamps out-of-range values to 0..100", () => {
    const { rerender } = render(<ProgressBar label="Progress" value={-5} />);
    const bar = screen.getByRole("progressbar", { name: "Progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("0");
    expect((bar.firstElementChild as HTMLElement | null)?.style.transform).toBe(
      "scaleX(0)",
    );

    rerender(<ProgressBar label="Progress" value={140} />);
    expect(bar.getAttribute("aria-valuenow")).toBe("100");
    expect((bar.firstElementChild as HTMLElement | null)?.style.transform).toBe(
      "scaleX(1)",
    );
  });

  it("omits aria-valuenow when the total is unknown and replaces the bar element when a value arrives", () => {
    const { rerender } = render(
      <ProgressBar label="Downloading Google's tool" />,
    );
    const bar = screen.getByRole("progressbar", {
      name: "Downloading Google's tool",
    });
    expect(bar.hasAttribute("aria-valuenow")).toBe(false);
    const indeterminateBar = bar.firstElementChild;
    expect(indeterminateBar).not.toBeNull();

    rerender(<ProgressBar label="Downloading Google's tool" value={3} />);
    const determinateBar = bar.firstElementChild as HTMLElement | null;
    expect(determinateBar).not.toBeNull();
    expect(determinateBar).not.toBe(indeterminateBar);
    expect(determinateBar?.style.transform).toBe("scaleX(0.03)");
  });
});
