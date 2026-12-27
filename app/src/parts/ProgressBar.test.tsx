import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ProgressBar } from "./ProgressBar";

describe("ProgressBar", () => {
  it("renders aria-valuenow when a value is given", () => {
    render(<ProgressBar label="Copying photos" value={42} />);
    const bar = screen.getByRole("progressbar", { name: "Copying photos" });
    expect(bar.getAttribute("aria-valuemin")).toBe("0");
    expect(bar.getAttribute("aria-valuemax")).toBe("100");
    expect(bar.getAttribute("aria-valuenow")).toBe("42");
  });

  it("clamps out-of-range values to 0..100", () => {
    const { rerender } = render(<ProgressBar label="Progress" value={-5} />);
    const bar = screen.getByRole("progressbar", { name: "Progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("0");

    rerender(<ProgressBar label="Progress" value={140} />);
    expect(bar.getAttribute("aria-valuenow")).toBe("100");
  });

  it("omits aria-valuenow when the total is unknown", () => {
    render(<ProgressBar label="Downloading connector" />);
    const bar = screen.getByRole("progressbar", {
      name: "Downloading connector",
    });
    expect(bar.hasAttribute("aria-valuenow")).toBe(false);
  });
});
