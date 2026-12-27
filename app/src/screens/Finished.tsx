import { useEffect, useRef, useState, type ReactNode } from "react";
import type { BackupReport } from "../api";
import { Bubble } from "../parts/Bubble";
import { Button } from "../parts/Button";
import { Mascot } from "../parts/Mascot";
import type { Talk } from "../talk";
import {
  formatBytes,
  formatCount,
  friendlyReason,
  kindName,
  placeName,
} from "../words";
import styles from "./Finished.module.css";

const LIST_LIMIT = 50;
const NUMBER_FORMAT = new Intl.NumberFormat("en");

export interface FinishedProps {
  report: BackupReport;
  talk: Talk;
  onOpenFolder: () => Promise<string | null>;
  onStartOver: () => void;
}

export function finishedHeading(report: BackupReport): string {
  if (!report.finished) {
    return "The backup did not finish";
  }
  const hasAnyLeft =
    report.failed.length > 0 ||
    report.refused.length > 0 ||
    report.skipped.length > 0 ||
    report.leftOut.length > 0;
  return hasAnyLeft
    ? "Backed up, except for some files"
    : "Your files are backed up";
}

interface ReportGroupProps<T> {
  title: string;
  items: readonly T[];
  keyFor: (item: T, index: number) => string;
  renderItem: (item: T) => ReactNode;
}

function ReportGroup<T>({
  title,
  items,
  keyFor,
  renderItem,
}: ReportGroupProps<T>) {
  if (items.length === 0) {
    return null;
  }
  const visible = items.slice(0, LIST_LIMIT);
  const remaining = items.length - LIST_LIMIT;
  return (
    <section className={styles.group}>
      <h2>{title}</h2>
      <ul className={styles.list}>
        {visible.map((item, index) => (
          <li key={keyFor(item, index)} className={styles.item}>
            {renderItem(item)}
          </li>
        ))}
      </ul>
      {remaining > 0 ? (
        <p className={styles.more}>and {NUMBER_FORMAT.format(remaining)} more</p>
      ) : null}
    </section>
  );
}

export function Finished({
  report,
  talk,
  onOpenFolder,
  onStartOver,
}: FinishedProps) {
  const [opening, setOpening] = useState(false);
  const [openError, setOpenError] = useState<string | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const heading = finishedHeading(report);
  const nothingNew =
    report.finished &&
    report.copied === 0 &&
    report.alreadyHad > 0 &&
    report.failed.length === 0 &&
    report.skipped.length === 0;

  const handleOpenFolder = () => {
    if (opening) {
      return;
    }
    setOpenError(null);
    setOpening(true);
    void onOpenFolder()
      .then((errorMessage) => {
        if (!mountedRef.current) {
          return;
        }
        setOpening(false);
        if (errorMessage !== null) {
          setOpenError(errorMessage);
        }
      })
      .catch(() => {
        if (!mountedRef.current) {
          return;
        }
        setOpening(false);
        setOpenError("Could not open the folder.");
      });
  };

  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <div className={styles.header}>
          <Mascot pose={talk.pose} />
          <div className={styles.headerText}>
            <h1 tabIndex={-1}>{heading}</h1>
            {!report.finished ? (
              <p className={styles.subtitle}>
                Back up again to carry on. Files already copied will not be
                copied twice.
              </p>
            ) : null}
            <div className={styles.bubbleWrap}>
              <Bubble stage={talk.stage} lines={talk.lines} tail="left" />
            </div>
          </div>
        </div>

        <div className={styles.summary}>
          {report.copied > 0 ? (
            <p className={styles.stat}>
              {formatCount(report.copied, "file", "files")} copied and checked (
              {formatBytes(report.copiedBytes)})
            </p>
          ) : nothingNew ? (
            <p className={styles.stat}>Nothing new to copy</p>
          ) : (
            <p className={styles.stat}>No new files were copied</p>
          )}
          {report.alreadyHad > 0 ? (
            <p className={styles.stat}>
              {formatCount(report.alreadyHad, "file", "files")} already there
            </p>
          ) : null}
          <p className={styles.folder}>{report.folder}</p>
        </div>

        <p className={styles.notice}>
          This backup does not include messages, call history, or data kept
          inside apps, such as WhatsApp chats Android does not share. Keep the
          phone as it is until you have moved those.
        </p>

        <ReportGroup
          title={`Storage Moota could not read (${NUMBER_FORMAT.format(report.skipped.length)})`}
          items={report.skipped}
          keyFor={(path, index) => `${path}-${index}`}
          renderItem={(path) => path}
        />

        <ReportGroup
          title={`Could not copy (${formatCount(report.failed.length, "file", "files")})`}
          items={report.failed}
          keyFor={(item, index) => `${item.path}-${index}`}
          renderItem={(item) => (
            <div className={styles.failedItem}>
              <span>{item.path}</span>
              <span className={styles.reason}>
                {friendlyReason(item.reason)}
              </span>
            </div>
          )}
        />

        <ReportGroup
          title={`Kept private by Android (${formatCount(report.refused.length, "place", "places")})`}
          items={report.refused}
          keyFor={(line, index) => `${line}-${index}`}
          renderItem={(line) => placeName(line)}
        />

        <ReportGroup
          title={`You left these out (${formatCount(report.leftOut.length, "kind", "kinds")})`}
          items={report.leftOut}
          keyFor={(item) => item.kind}
          renderItem={(item) =>
            `${kindName(item.kind)}: ${formatCount(item.files, "file", "files")} (${formatBytes(item.bytes)})`
          }
        />
      </div>

      <div className={styles.footer}>
        {openError !== null ? (
          <p className={styles.footerError} role="alert">
            {openError}
          </p>
        ) : null}
        {report.finished ? (
          <>
            <Button
              variant="primary"
              disabled={opening}
              onClick={handleOpenFolder}
            >
              Open backup folder
            </Button>
            <Button variant="secondary" onClick={onStartOver}>
              Back up again
            </Button>
          </>
        ) : (
          <>
            <Button variant="primary" onClick={onStartOver}>
              Back up again
            </Button>
            <Button
              variant="secondary"
              disabled={opening}
              onClick={handleOpenFolder}
            >
              Open backup folder
            </Button>
          </>
        )}
      </div>
    </section>
  );
}
