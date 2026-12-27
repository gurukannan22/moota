import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import type { UnlistenFn } from "../api";
import { stubDialog } from "../test-dialog";
import { CloseDialog } from "./CloseDialog";

let restoreDialog: (() => void) | null = null;

beforeAll(() => {
  restoreDialog = stubDialog();
});

afterAll(() => {
  restoreDialog?.();
});

function createCloseChannel() {
  let handler: (() => void) | null = null;
  const unlisten = vi.fn<UnlistenFn>();
  const onCloseAsked = vi.fn<(cb: () => void) => Promise<UnlistenFn>>((cb) => {
    handler = cb;
    return Promise.resolve(unlisten);
  });
  return {
    onCloseAsked,
    unlisten,
    emit: () => {
      if (handler !== null) {
        handler();
      }
    },
  };
}

function createDeferred<T>() {
  let resolveFn: (value: T) => void = () => {
    throw new Error("Deferred not initialized");
  };
  const promise = new Promise<T>((resolve) => {
    resolveFn = resolve;
  });
  return { promise, resolve: resolveFn };
}

describe("CloseDialog", () => {
  it("opens on close-asked, focuses Keep going, and closes on Keep going when a backup is running", async () => {
    const channel = createCloseChannel();
    const onStopAndClose = vi.fn<() => Promise<string | null>>(() =>
      Promise.resolve(null),
    );

    render(
      <CloseDialog
        backupRunning
        onCloseAsked={channel.onCloseAsked}
        onStopAndClose={onStopAndClose}
      />,
    );

    expect(screen.queryByRole("dialog")).toBeNull();

    await waitFor(() => {
      expect(channel.onCloseAsked).toHaveBeenCalledTimes(1);
    });

    act(() => {
      channel.emit();
    });

    const dialog = screen.getByRole("dialog", {
      name: "Stop the backup and close?",
    });
    expect(dialog).toBeTruthy();
    expect(
      screen.getByText("What was already copied stays. Next time it carries on."),
    ).toBeTruthy();

    const keepGoing = screen.getByRole("button", { name: "Keep going" });
    expect(document.activeElement).toBe(keepGoing);

    fireEvent.click(keepGoing);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onStopAndClose).not.toHaveBeenCalled();
  });

  it("uses non-backup wording when another job is running", async () => {
    const channel = createCloseChannel();
    const onStopAndClose = vi.fn<() => Promise<string | null>>(() =>
      Promise.resolve(null),
    );

    render(
      <CloseDialog
        backupRunning={false}
        onCloseAsked={channel.onCloseAsked}
        onStopAndClose={onStopAndClose}
      />,
    );

    await waitFor(() => {
      expect(channel.onCloseAsked).toHaveBeenCalledTimes(1);
    });

    act(() => {
      channel.emit();
    });

    expect(
      screen.getByRole("dialog", { name: "Stop and close Moota?" }),
    ).toBeTruthy();
    expect(screen.getByText("Anything still running will stop.")).toBeTruthy();
  });

  it("closes on Escape and on native cancel event", async () => {
    const channel = createCloseChannel();
    const onStopAndClose = vi.fn<() => Promise<string | null>>(() =>
      Promise.resolve(null),
    );

    render(
      <CloseDialog
        backupRunning
        onCloseAsked={channel.onCloseAsked}
        onStopAndClose={onStopAndClose}
      />,
    );

    await waitFor(() => {
      expect(channel.onCloseAsked).toHaveBeenCalledTimes(1);
    });

    act(() => {
      channel.emit();
    });
    const dialog = screen.getByRole("dialog", {
      name: "Stop the backup and close?",
    });
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();

    act(() => {
      channel.emit();
    });
    const reopened = screen.getByRole("dialog", {
      name: "Stop the backup and close?",
    });
    fireEvent(reopened, new Event("cancel", { cancelable: true }));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("shows an error on failure, keeps state on a second event, and retries to success", async () => {
    const channel = createCloseChannel();
    const onStopAndClose = vi
      .fn<() => Promise<string | null>>()
      .mockResolvedValueOnce("Could not stop yet. Try again.")
      .mockResolvedValueOnce(null);

    render(
      <CloseDialog
        backupRunning
        onCloseAsked={channel.onCloseAsked}
        onStopAndClose={onStopAndClose}
      />,
    );

    await waitFor(() => {
      expect(channel.onCloseAsked).toHaveBeenCalledTimes(1);
    });

    act(() => {
      channel.emit();
    });

    fireEvent.click(screen.getByRole("button", { name: "Stop and close" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.getByText("Could not stop yet. Try again.")).toBeTruthy();

    act(() => {
      channel.emit();
    });
    expect(screen.getByText("Could not stop yet. Try again.")).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Stop and close" }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
    expect(onStopAndClose).toHaveBeenCalledTimes(2);
  });

  it("disables buttons while stopping is in flight", async () => {
    const channel = createCloseChannel();
    const deferred = createDeferred<string | null>();
    const onStopAndClose = vi.fn<() => Promise<string | null>>(
      () => deferred.promise,
    );

    render(
      <CloseDialog
        backupRunning
        onCloseAsked={channel.onCloseAsked}
        onStopAndClose={onStopAndClose}
      />,
    );

    await waitFor(() => {
      expect(channel.onCloseAsked).toHaveBeenCalledTimes(1);
    });

    act(() => {
      channel.emit();
    });

    fireEvent.click(screen.getByRole("button", { name: "Stop and close" }));
    expect(
      screen.getByRole("button", { name: "Stopping" }).hasAttribute("disabled"),
    ).toBe(true);
    expect(
      screen.getByRole("button", { name: "Keep going" }).hasAttribute("disabled"),
    ).toBe(true);

    act(() => {
      deferred.resolve(null);
    });

    await waitFor(() => {
      expect(screen.queryByRole("dialog")).toBeNull();
    });
  });

  it("calls unlisten even when listen resolves after unmount", async () => {
    const unlisten = vi.fn<UnlistenFn>();
    const deferred = createDeferred<UnlistenFn>();
    const onCloseAsked = vi.fn<(cb: () => void) => Promise<UnlistenFn>>(
      () => deferred.promise,
    );

    const { unmount } = render(
      <CloseDialog
        backupRunning={false}
        onCloseAsked={onCloseAsked}
        onStopAndClose={() => Promise.resolve(null)}
      />,
    );

    unmount();
    expect(unlisten).not.toHaveBeenCalled();

    await act(async () => {
      deferred.resolve(unlisten);
      await Promise.resolve();
    });

    expect(unlisten).toHaveBeenCalledTimes(1);
  });
});
