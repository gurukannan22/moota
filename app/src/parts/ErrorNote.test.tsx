import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ErrorNote } from "./ErrorNote";

describe("ErrorNote", () => {
  it("puts only the sentence inside role=alert and keeps details reachable in the page", () => {
    const technical = "exit status 126: find: exec stat: Argument list too long";
    render(
      <ErrorNote
        sentence="Moota could not finish looking through your phone."
        details={technical}
      />,
    );

    const alert = screen.getByRole("alert");
    expect(alert.textContent).toBe(
      "Moota could not finish looking through your phone.",
    );
    expect(alert.textContent).not.toContain(technical);
    expect(screen.getByText("Show details")).toBeTruthy();
    expect(screen.getByText(technical).textContent).toBe(technical);
  });

  it("hides Show details when details is null", () => {
    render(
      <ErrorNote
        sentence="Choose at least one kind of file to back up."
        details={null}
      />,
    );

    expect(screen.getByRole("alert").textContent).toBe(
      "Choose at least one kind of file to back up.",
    );
    expect(screen.queryByText("Show details")).toBeNull();
  });
});
