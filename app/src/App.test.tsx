import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import App from "./App";

afterEach(() => {
  clearMocks();
});

describe("App", () => {
  it("renders the app heading, summary, and version", async () => {
    mockIPC((cmd) => {
      if (cmd === "plugin:app|version") {
        return "0.1.1";
      }
      return undefined;
    });

    render(<App />);

    expect(screen.getByRole("heading", { name: "Moota" })).toBeTruthy();
    expect(screen.getByText(/^Phone backup is on its way\./)).toBeTruthy();
    expect(await screen.findByText("Version 0.1.1")).toBeTruthy();
  });

  it("says so when the version cannot be read", async () => {
    mockIPC(() => {
      throw new Error("no version");
    });

    render(<App />);

    expect(await screen.findByText("Version unavailable")).toBeTruthy();
  });
});
