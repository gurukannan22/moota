import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { Trip } from "./Trip";

describe("Trip", () => {
  it("renders an empty progressbar without aria-valuenow while preparing", () => {
    const { container } = render(
      <Trip mode="preparing" pose="ready" label="Getting ready" />,
    );
    const bar = screen.getByRole("progressbar", { name: "Getting ready" });
    expect(bar.hasAttribute("aria-valuenow")).toBe(false);
    expect(bar.childElementCount).toBe(0);
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-ready.svg",
    );
    expect(container.querySelector("img")?.getAttribute("width")).toBe("220");
    const svgs = container.querySelectorAll("svg");
    expect(svgs.length).toBe(2);
    for (const svg of svgs) {
      expect(svg.getAttribute("aria-hidden")).toBe("true");
    }
  });

  it("fills the cable with scaleX and keeps the same runner element when the pose changes", () => {
    const { container, rerender } = render(
      <Trip mode="running" pose="photos" label="Copying photos" value={14} />,
    );
    const bar = screen.getByRole("progressbar", { name: "Copying photos" });
    expect(bar.getAttribute("aria-valuenow")).toBe("14");
    const fill = bar.firstElementChild as HTMLElement | null;
    expect(fill?.style.transform).toBe("scaleX(0.14)");
    expect(fill?.style.width).toBe("");

    const runnerBefore = container.querySelector("img")?.parentElement?.parentElement;
    rerender(
      <Trip mode="running" pose="videos" label="Copying videos" value={40} />,
    );
    const runnerAfter = container.querySelector("img")?.parentElement?.parentElement;
    expect(runnerAfter).toBe(runnerBefore);
    expect(container.querySelector("img")?.getAttribute("src")).toContain(
      "moota-videos.svg",
    );
  });

  it("keeps the bar value while paused and shows the plug when unplugged", () => {
    const { container, rerender } = render(
      <Trip mode="paused" pose="paused" label="Backup progress" value={55} />,
    );
    const bar = screen.getByRole("progressbar", { name: "Backup progress" });
    expect(bar.getAttribute("aria-valuenow")).toBe("55");
    expect(container.querySelectorAll("svg").length).toBe(2);

    rerender(
      <Trip
        mode="unplugged"
        pose="unplugged"
        label="Backup progress"
        value={55}
      />,
    );
    expect(bar.getAttribute("aria-valuenow")).toBe("55");
    expect(container.querySelectorAll("svg").length).toBe(3);
  });
});
