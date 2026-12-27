import { useEffect, useId, useRef, useState } from "react";
import type { UnlistenFn } from "../api";
import { Button } from "./Button";
import styles from "./CloseDialog.module.css";

export interface CloseDialogProps {
  backupRunning: boolean;
  onCloseAsked: (handler: () => void) => Promise<UnlistenFn>;
  onStopAndClose: () => Promise<string | null>;
}

export function CloseDialog({
  backupRunning,
  onCloseAsked,
  onStopAndClose,
}: CloseDialogProps) {
  const [open, setOpen] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialogRef = useRef<HTMLDialogElement | null>(null);
  const keepGoingRef = useRef<HTMLButtonElement | null>(null);
  const mountedRef = useRef(true);
  const titleId = useId();
  const descriptionId = useId();

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: UnlistenFn | null = null;

    void onCloseAsked(() => {
      if (!cancelled) {
        setOpen((wasOpen) => (wasOpen ? wasOpen : true));
      }
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {
        // Listening failure must not break the rest of the app.
      });

    return () => {
      cancelled = true;
      if (unlisten !== null) {
        unlisten();
      }
    };
  }, [onCloseAsked]);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }
    if (open) {
      if (!dialog.open) {
        dialog.showModal();
        keepGoingRef.current?.focus();
      }
    } else if (dialog.open) {
      dialog.close();
    }
  }, [open]);

  const handleKeepGoing = () => {
    if (stopping) {
      return;
    }
    setError(null);
    setOpen(false);
  };

  const handleStopAndClose = () => {
    if (stopping) {
      return;
    }
    setError(null);
    setStopping(true);
    void onStopAndClose()
      .then((errorMessage) => {
        if (!mountedRef.current) {
          return;
        }
        setStopping(false);
        if (errorMessage !== null) {
          setError(errorMessage);
        } else {
          setOpen(false);
        }
      })
      .catch(() => {
        if (!mountedRef.current) {
          return;
        }
        setStopping(false);
        setError("Something went wrong. Try again.");
      });
  };

  const title = backupRunning
    ? "Stop the backup and close?"
    : "Stop and close Moota?";
  const description = backupRunning
    ? "What was already copied stays. Next time it carries on."
    : "Anything still running will stop.";

  return (
    <dialog
      ref={dialogRef}
      className={styles.dialog}
      aria-labelledby={titleId}
      aria-describedby={descriptionId}
      onCancel={(event) => {
        event.preventDefault();
        handleKeepGoing();
      }}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          handleKeepGoing();
        }
      }}
    >
      <div className={styles.body}>
        <h2 id={titleId} className={styles.title}>
          {title}
        </h2>
        <p id={descriptionId} className={styles.text}>
          {description}
        </p>
        {error !== null ? (
          <p className={styles.error} role="alert">
            {error}
          </p>
        ) : null}
        <div className={styles.actions}>
          <Button
            ref={keepGoingRef}
            variant="secondary"
            disabled={stopping}
            onClick={handleKeepGoing}
          >
            Keep going
          </Button>
          <Button
            variant="primary"
            disabled={stopping}
            onClick={handleStopAndClose}
          >
            {stopping ? "Stopping" : "Stop and close"}
          </Button>
        </div>
      </div>
    </dialog>
  );
}
