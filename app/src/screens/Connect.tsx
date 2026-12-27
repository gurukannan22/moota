import type { ListedPhone, PhoneInfo, PhoneStatus } from "../api";
import type { ConnectError, DownloadState } from "../flow";
import { Button } from "../parts/Button";
import { ErrorNote } from "../parts/ErrorNote";
import { Greeting } from "../parts/Greeting";
import { ProgressBar } from "../parts/ProgressBar";
import type { Talk } from "../talk";
import { errorWords, formatBytes, percent } from "../words";
import styles from "./Connect.module.css";

export type ConnectProps =
  | {
      step: "scanning";
      phone: PhoneInfo;
      talk: Talk;
    }
  | {
      step: "connect";
      status: PhoneStatus | null;
      error: ConnectError | null;
      download: DownloadState;
      talk: Talk;
      onChoosePhone: (serial: string) => void;
      onDownloadTool: () => void;
      onStopDownload: () => void;
      onTryAgain: () => void;
    };

function phoneLabels(phones: ListedPhone[]): Map<string, string> {
  const counts = new Map<string, number>();
  for (const phone of phones) {
    const base = phone.model ?? "Android phone";
    counts.set(base, (counts.get(base) ?? 0) + 1);
  }
  const labels = new Map<string, string>();
  for (const phone of phones) {
    const base = phone.model ?? "Android phone";
    const isDuplicate = (counts.get(base) ?? 0) > 1;
    labels.set(
      phone.serial,
      isDuplicate ? `${base} (${phone.serial.slice(-4)})` : base,
    );
  }
  return labels;
}

export function Connect(props: ConnectProps) {
  if (props.step === "scanning") {
    return (
      <section className={styles.screen}>
        <div className={styles.body}>
          <div className={styles.center}>
            <Greeting talk={props.talk} />
            <h1 tabIndex={-1}>Looking through your phone</h1>
            {props.phone.model !== null ? (
              <p className={styles.model}>{props.phone.model}</p>
            ) : (
              <p className={styles.lead}>Your phone</p>
            )}
          </div>
        </div>
      </section>
    );
  }

  const {
    status,
    error,
    download,
    talk,
    onChoosePhone,
    onDownloadTool,
    onStopDownload,
    onTryAgain,
  } = props;

  const isDownloading = download !== null;
  const totalBytes =
    download === null || download === "starting" ? null : download.totalBytes;
  const doneBytes =
    download === null || download === "starting" ? 0 : download.doneBytes;
  const downloadPercent =
    totalBytes !== null && totalBytes > 0
      ? percent(doneBytes, totalBytes)
      : undefined;

  const labels =
    status?.state === "several" ? phoneLabels(status.phones) : null;

  const heading =
    !isDownloading && status?.state === "unauthorized"
      ? "Tap Allow on your phone"
      : "Connect your phone";

  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <div className={styles.center}>
          <Greeting talk={talk} />
          <h1 tabIndex={-1}>{heading}</h1>

          {isDownloading ? (
            <div className={styles.progressBlock}>
              <ProgressBar
                label="Downloading Google's tool"
                value={downloadPercent}
              />
              <p className={styles.progressText}>
                {download === "starting"
                  ? "Starting download"
                  : totalBytes !== null &&
                      totalBytes > 0 &&
                      downloadPercent !== undefined
                    ? `${formatBytes(doneBytes)} of ${formatBytes(totalBytes)} (${downloadPercent}%)`
                    : `${formatBytes(doneBytes)} downloaded`}
              </p>
            </div>
          ) : status === null ? (
            error === null ? (
              <p className={styles.lead}>Looking for a phone</p>
            ) : null
          ) : status.state === "noPhone" ? (
            <>
              <ol className={styles.steps}>
                <li>Open Settings, then About phone.</li>
                <li>Tap Build number seven times.</li>
                <li>Go back and open Developer options (often under System).</li>
                <li>Turn on USB debugging.</li>
                <li>Connect the cable.</li>
              </ol>
              <p className={styles.note}>
                Menu names differ a little between phones.
              </p>
            </>
          ) : status.state === "unauthorized" ? (
            <p className={styles.lead}>
              Unlock the phone and tap Allow, so this computer can read it.
            </p>
          ) : status.state === "offline" ? (
            <p className={styles.lead}>Unplug the cable and plug it in again</p>
          ) : status.state === "ready" ? (
            <p className={styles.model}>{status.phone.model ?? "Your phone"}</p>
          ) : status.state === "noTool" ? (
            <p className={styles.lead}>
              Moota needs a small free tool from Google to read your phone.
            </p>
          ) : status.state === "several" ? (
            <>
              <p className={styles.lead}>Choose which phone to back up</p>
              <div className={styles.phoneList}>
                {status.phones.map((phone) => {
                  const label =
                    labels?.get(phone.serial) ?? phone.model ?? "Android phone";
                  return (
                    <Button
                      key={phone.serial}
                      variant="secondary"
                      className={styles.phoneButton}
                      disabled={!phone.ready}
                      onClick={() => {
                        onChoosePhone(phone.serial);
                      }}
                    >
                      <span className={styles.phoneName}>{label}</span>
                      {!phone.ready ? (
                        <span className={styles.phoneHint}>
                          Unlock it and tap Allow
                        </span>
                      ) : null}
                    </Button>
                  );
                })}
              </div>
            </>
          ) : null}

          {error !== null ? (
            <div className={styles.errorBox}>
              <ErrorNote {...errorWords(error, error.during)} />
              <Button variant="secondary" onClick={onTryAgain}>
                Try again
              </Button>
            </div>
          ) : null}

          {isDownloading ? (
            <div className={styles.actions}>
              <Button variant="secondary" onClick={onStopDownload}>
                Stop
              </Button>
            </div>
          ) : status?.state === "noTool" ? (
            <div className={styles.actions}>
              <Button variant="primary" onClick={onDownloadTool}>
                Download from Google
              </Button>
            </div>
          ) : null}
        </div>
      </div>
    </section>
  );
}
