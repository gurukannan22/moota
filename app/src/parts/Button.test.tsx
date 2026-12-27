import { fireEvent, render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { Button } from "./Button";

describe("Button", () => {
  it("renders a button with type button by default and fires onClick", () => {
    const onClick = vi.fn<() => void>();
    render(<Button onClick={onClick}>Back up everything</Button>);

    const button = screen.getByRole("button", { name: "Back up everything" });
    expect(button.getAttribute("type")).toBe("button");
    fireEvent.click(button);
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("respects disabled and variant props", () => {
    const onClick = vi.fn<() => void>();
    render(
      <Button variant="secondary" disabled onClick={onClick}>
        Pause
      </Button>,
    );

    const button = screen.getByRole("button", { name: "Pause" });
    expect(button.hasAttribute("disabled")).toBe(true);
    fireEvent.click(button);
    expect(onClick).not.toHaveBeenCalled();
  });
});
