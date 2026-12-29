import type { FlowState } from "../flow";
import { Bubble } from "../parts/Bubble";
import { Button } from "../parts/Button";
import { Trip } from "../parts/Trip";
import type { Talk } from "../talk";
import {
  copyingWords,
  formatBytes,
  formatProgressCount,
  formatTimeLeft,
  personalCopyingWords,
  percent,
} from "../words";
import styles from "./Copying.module.css";

export type CopyingState = Extract<
  FlowState,
  { step: "copying" | "paused" | "unplugged" }
>;

export interface CopyingProps {
  state: CopyingState;
  talk: Talk;
  onPause: () => void;
  onResume: () => void;
  onStartOver: () => void;
}

export function Copying({
  state,
  talk,
  onPause,
  onResume,
  onStartOver,
}: CopyingProps) {
  const { progress } = state;
  const personal = progress?.personal;
  const personalHeading = personal === undefined ? null : personalCopyingWords(personal.kind);
  const personalCount = personal?.done !== undefined && personal.total !== undefined && !(personal.done === 0 && personal.total === 0)
    ? `${new Intl.NumberFormat("en").format(personal.done)} of ${new Intl.NumberFormat("en").format(personal.total)}`
    : null;
  const pct = personal !== undefined ? undefined :
    progress !== null && progress.totalBytes > 0
      ? percent(progress.doneBytes, progress.totalBytes)
      : undefined;

  if (state.step === "paused") {
    return (
      <section className={styles.screen}>
        <div className={styles.body}>
          <div className={styles.center}>
            <div className={styles.bubbleWrap}>
              <Bubble stage={talk.stage} lines={talk.lines} tail="down" />
            </div>
            <Trip
              mode="paused"
              pose={talk.pose}
              label="Backup progress"
              value={pct}
            />
            <h1 tabIndex={-1}>Paused</h1>
            {progress !== null ? (
              personal !== undefined ? (personalCount === null ? null : <p className={styles.meta}>{personalCount}</p>) :
              <div className={styles.stats}>
                <div className={styles.progressRow}>
                  {pct !== undefined ? (
                    <span className={styles.percent}>{pct}%</span>
                  ) : null}
                  <span>
                    {formatProgressCount(
                      progress.doneFiles,
                      progress.totalFiles,
                      "file",
                      "files",
                    )}{" "}
                    done
                  </span>
                </div>
                <p className={styles.meta}>
                  {formatBytes(progress.doneBytes)} of{" "}
                  {formatBytes(progress.totalBytes)}
                </p>
              </div>
            ) : (
              <p className={styles.lead}>Files already in the backup will not be copied again.</p>
            )}
            <div className={styles.actions}>
              <Button variant="primary" onClick={onResume}>
                Carry on
              </Button>
              <Button variant="secondary" onClick={onStartOver}>
                Go back to the start
              </Button>
            </div>
          </div>
        </div>
      </section>
    );
  }

  if (state.step === "unplugged") {
    const needsPermission = state.status?.state === "unauthorized";
    const heading = needsPermission
      ? "Tap Allow on your phone"
      : "The cable came out";
    const statusText = needsPermission
      ? "Unlock the phone and tap Allow, so this computer can read it."
      : state.status?.state === "offline"
        ? "Unplug the cable and plug it in again"
        : "Plug it back in and it carries on";

    return (
      <section className={styles.screen}>
        <div className={styles.body}>
          <div className={styles.center}>
            <div className={styles.bubbleWrap}>
              <Bubble stage={talk.stage} lines={talk.lines} tail="down" />
            </div>
            <Trip
              mode="unplugged"
              pose={talk.pose}
              label="Backup progress"
              value={pct}
            />
            <h1 tabIndex={-1}>{heading}</h1>
            <p className={styles.lead}>{statusText}</p>
            {progress !== null ? (
              <p className={styles.meta}>
                {formatProgressCount(
                  progress.doneFiles,
                  progress.totalFiles,
                  "file",
                  "files",
                )}{" "}
                done
              </p>
            ) : null}
            <div className={styles.actions}>
              <Button variant="secondary" onClick={onStartOver}>
                Go back to the start
              </Button>
            </div>
          </div>
        </div>
      </section>
    );
  }

  const heading = personalHeading ?? (
    progress !== null ? copyingWords(progress.kind) : "Getting ready"
  );

  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <div className={styles.center}>
          <div className={styles.bubbleWrap}>
            <Bubble stage={talk.stage} lines={talk.lines} tail="down" />
          </div>
          <Trip
            mode={progress !== null ? "running" : "preparing"}
            pose={personal !== undefined ? "documents" : talk.pose}
            label={heading}
            value={pct}
          />
          <h1 tabIndex={-1}>{heading}</h1>
          <div className={styles.stats}>
            {personal !== undefined ? <p className={styles.meta}>{personalCount ?? "Reading from the phone"}</p> : null}
            {personal === undefined && progress !== null ? (
              <>
                <div className={styles.progressRow}>
                  {pct !== undefined ? (
                    <span className={styles.percent}>{pct}%</span>
                  ) : null}
                  <span>
                    {formatProgressCount(
                      progress.doneFiles,
                      progress.totalFiles,
                      "file",
                      "files",
                    )}{" "}
                    · {formatBytes(progress.doneBytes)} of{" "}
                    {formatBytes(progress.totalBytes)}
                  </span>
                </div>
                <p className={styles.meta}>
                  {formatTimeLeft(progress.secondsLeft)}
                </p>
              </>
            ) : personal === undefined ? (
              <p className={styles.meta}>Working out what needs to be copied</p>
            ) : null}
          </div>
          <div className={styles.actions}>
            <Button
              variant="secondary"
              disabled={state.pausing}
              onClick={onPause}
            >
              {state.pausing ? "Pausing" : "Pause"}
            </Button>
          </div>
        </div>
      </div>
    </section>
  );
}
