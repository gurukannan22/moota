import type { FlowState } from "../flow";
import { Button } from "../parts/Button";
import { Mascot } from "../parts/Mascot";
import { ProgressBar } from "../parts/ProgressBar";
import {
  copyingWords,
  formatBytes,
  formatCount,
  formatTimeLeft,
  percent,
} from "../words";
import styles from "./Copying.module.css";

export type CopyingState = Extract<
  FlowState,
  { step: "copying" | "paused" | "unplugged" }
>;

export interface CopyingProps {
  state: CopyingState;
  onPause: () => void;
  onResume: () => void;
  onStartOver: () => void;
}

export function Copying({
  state,
  onPause,
  onResume,
  onStartOver,
}: CopyingProps) {
  const { progress } = state;
  const pct =
    progress !== null && progress.totalBytes > 0
      ? percent(progress.doneBytes, progress.totalBytes)
      : undefined;

  if (state.step === "paused") {
    return (
      <section className={styles.screen}>
        <div className={styles.body}>
          <Mascot pose="paused" />
          <h1 tabIndex={-1}>Paused</h1>
          {progress !== null ? (
            <div className={styles.progressBlock}>
              <ProgressBar label="Backup progress" value={pct} />
              <div className={styles.progressRow}>
                <span>
                  {formatCount(progress.doneFiles, "file", "files")} of{" "}
                  {formatCount(progress.totalFiles, "file", "files")} done
                </span>
                {pct !== undefined ? (
                  <span className={styles.percent}>{pct}%</span>
                ) : null}
              </div>
              <p className={styles.meta}>
                {formatBytes(progress.doneBytes)} of{" "}
                {formatBytes(progress.totalBytes)}
              </p>
            </div>
          ) : (
            <p className={styles.lead}>What was already copied is safe.</p>
          )}
        </div>
        <div className={styles.footer}>
          <Button variant="primary" onClick={onResume}>
            Carry on
          </Button>
          <Button variant="secondary" onClick={onStartOver}>
            Go back to the start
          </Button>
        </div>
      </section>
    );
  }

  if (state.step === "unplugged") {
    const statusText =
      state.status?.state === "unauthorized"
        ? "Unlock the phone and tap Allow"
        : state.status?.state === "offline"
          ? "Unplug the cable and plug it in again"
          : "Plug it back in and it carries on";

    return (
      <section className={styles.screen}>
        <div className={styles.body}>
          <Mascot pose="unplugged" />
          <h1 tabIndex={-1}>The cable came out</h1>
          <p className={styles.lead}>{statusText}</p>
          {progress !== null ? (
            <p className={styles.meta}>
              {formatCount(progress.doneFiles, "file", "files")} of{" "}
              {formatCount(progress.totalFiles, "file", "files")} done
            </p>
          ) : null}
        </div>
        <div className={styles.footer}>
          <Button variant="secondary" onClick={onStartOver}>
            Go back to the start
          </Button>
        </div>
      </section>
    );
  }

  const heading =
    progress !== null ? copyingWords(progress.kind) : "Getting ready";

  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <Mascot pose={progress !== null ? progress.kind : "ready"} />
        <h1 tabIndex={-1}>{heading}</h1>
        <div className={styles.progressBlock}>
          <ProgressBar label={heading} value={pct} />
          {progress !== null ? (
            <>
              <div className={styles.progressRow}>
                <span>
                  {formatCount(progress.doneFiles, "file", "files")} of{" "}
                  {formatCount(progress.totalFiles, "file", "files")} ·{" "}
                  {formatBytes(progress.doneBytes)} of{" "}
                  {formatBytes(progress.totalBytes)}
                </span>
                {pct !== undefined ? (
                  <span className={styles.percent}>{pct}%</span>
                ) : null}
              </div>
              <p className={styles.meta}>
                {formatTimeLeft(progress.secondsLeft)}
              </p>
            </>
          ) : (
            <p className={styles.meta}>Working out what needs to be copied</p>
          )}
        </div>
      </div>
      <div className={styles.footer}>
        <Button variant="secondary" disabled={state.pausing} onClick={onPause}>
          {state.pausing ? "Pausing" : "Pause"}
        </Button>
      </div>
    </section>
  );
}
