import { render } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { Mascot, type MascotPose } from "./Mascot";

const ALL_POSES: readonly MascotPose[] = [
  "waiting",
  "asking",
  "connected",
  "looking",
  "ready",
  "paused",
  "unplugged",
  "done",
  "oops",
  "photos",
  "videos",
  "music",
  "documents",
  "chats",
  "other",
];

const mascotFiles = import.meta.glob("../assets/mascot/moota-*.svg");

describe("Mascot", () => {
  it("renders a decorative image with empty alt text and fixed dimensions", () => {
    const { container } = render(<Mascot pose="ready" />);
    const img = container.querySelector("img");
    expect(img).not.toBeNull();
    expect(img?.getAttribute("alt")).toBe("");
    expect(img?.getAttribute("src")).toContain("moota-ready.svg");
    expect(img?.getAttribute("width")).toBe("160");
    expect(img?.getAttribute("height")).toBe("152");
  });

  it("supports the large 220px size", () => {
    const { container } = render(<Mascot pose="ready" size={220} />);
    const img = container.querySelector("img");
    expect(img?.getAttribute("width")).toBe("220");
    expect(img?.getAttribute("height")).toBe("209");
  });

  it("changes src only when the pose changes", () => {
    const { container, rerender } = render(<Mascot pose="photos" />);
    const img = container.querySelector("img");
    const photosSrc = img?.getAttribute("src");
    expect(photosSrc).toContain("moota-photos.svg");

    rerender(<Mascot pose="photos" />);
    expect(img?.getAttribute("src")).toBe(photosSrc);

    rerender(<Mascot pose="videos" />);
    expect(img?.getAttribute("src")).toContain("moota-videos.svg");
    expect(img?.getAttribute("src")).not.toBe(photosSrc);
  });

  it("maps every pose to a distinct non-empty asset that exists on disk", () => {
    const availablePaths = Object.keys(mascotFiles);
    const seen = new Set<string>();
    const { container, rerender } = render(<Mascot pose="ready" />);

    for (const pose of ALL_POSES) {
      rerender(<Mascot pose={pose} />);
      const src = container.querySelector("img")?.getAttribute("src") ?? "";
      expect(src.length).toBeGreaterThan(0);
      expect(src).toContain(`moota-${pose}.svg`);
      expect(availablePaths).toContain(`../assets/mascot/moota-${pose}.svg`);
      expect(seen.has(src)).toBe(false);
      seen.add(src);
    }

    expect(seen.size).toBe(ALL_POSES.length);
  });
});
