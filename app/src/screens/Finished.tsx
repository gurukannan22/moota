import { useEffect, useRef, useState, type ReactNode } from "react";
import type { BackupReport, PersonalKind, PersonalResult } from "../api";
import { Bubble } from "../parts/Bubble";
import { Button } from "../parts/Button";
import { Mascot } from "../parts/Mascot";
import type { Talk } from "../talk";
import { hasFileProblems, hasSomethingLeft } from "../report";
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
  if (!hasSomethingLeft(report)) return "Your files are backed up";
  return hasFileProblems(report)
    ? "Backed up, except for some files"
    : "Backed up, except for some things";
}

const PERSONAL_LABELS: Record<PersonalKind, string> = {
  messages: "messages",
  contacts: "contacts",
  calls: "call history",
  calendar: "calendar",
};

function savedPersonalLine(result: PersonalResult): string {
  const count = result.saved ?? 0;
  const labels = {
    messages: ["message", "messages"],
    contacts: ["contact", "contacts"],
    calls: ["call", "calls"],
    calendar: ["calendar event", "calendar events"],
  } as const;
  const [singular, plural] = labels[result.kind];
  if (count === 0) {
    const empty = {
      messages: "No messages found",
      contacts: "No contacts found",
      calls: "No calls found",
      calendar: "No calendar events found",
    } as const;
    return empty[result.kind];
  }
  const saved = `${NUMBER_FORMAT.format(count)} ${count === 1 ? singular : plural} saved`;
  if (result.kind !== "messages" || result.attachments === 0) return saved;
  const attachments = result.attachments;
  return `${saved}, with ${NUMBER_FORMAT.format(attachments)} ${attachments === 1 ? "picture or other attachment" : "pictures and other attachments"}`;
}

function sentenceList(items: readonly string[]): string {
  if (items.length < 2) return items[0] ?? "";
  if (items.length === 2) return `${items[0]} and ${items[1]}`;
  return `${items.slice(0, -1).join(", ")} and ${items[items.length - 1]}`;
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
    report.skipped.length === 0 &&
    !report.personal.some((item) => (item.saved ?? 0) > 0);
  const personal = report.personal;
  const leftOutPersonal = report.personalLeftOut;
  const missingPersonal = new Set<PersonalKind>();
  const validSaved = new Set(personal
    .filter((item) => item.saved !== null && item.refused === null)
    .map((item) => item.kind));
  for (const kind of ["messages", "contacts", "calls", "calendar"] as const) {
    if (!validSaved.has(kind)) missingPersonal.add(kind);
  }
  const missingLabels = (["messages", "contacts", "calls", "calendar"] as const)
    .filter((kind) => missingPersonal.has(kind))
    .map((kind) => PERSONAL_LABELS[kind]);
  const savedMessages = personal.some((item) => item.kind === "messages" && item.saved !== null && item.saved > 0 && item.refused === null);
  const refusedPersonal = personal.filter((item) => item.refused !== null || item.saved === null);
  const noticeSentences = [
    missingLabels.length > 0 ? `This backup does not include ${sentenceList(missingLabels)}.` : null,
    "Data kept inside apps, such as WhatsApp chats Android does not share, is not included.",
    savedMessages ? "Drafts and picture messages never downloaded are not included." : null,
    "Keep the phone as it is until you have moved what is missing.",
  ].filter((sentence): sentence is string => sentence !== null);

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
          {personal.filter((item) => item.saved !== null && item.refused === null).map((item) => (
            <p className={styles.stat} key={item.kind}>{savedPersonalLine(item)}</p>
          ))}
          <p className={styles.folder}>{report.folder}</p>
        </div>

        <p className={styles.notice}>
          {noticeSentences.join(" ")}
        </p>

        {refusedPersonal.map((item) => (
          <p className={styles.notice} key={`${item.kind}-refused`}>
            Moota could not read your {PERSONAL_LABELS[item.kind]}. {item.kind === "calendar" || item.kind === "calls" ? "It is" : "They are"} not in this backup.
          </p>
        ))}

        <ReportGroup
          title={`Storage Moota could not read (${NUMBER_FORMAT.format(report.skipped.length)})`}
          items={report.skipped}
          keyFor={(path, index) => `${path}-${index}`}
          renderItem={(path) => path}
        />

        {personal.filter((item) => item.problems.length > 0).map((item) => (
          <ReportGroup
            key={`${item.kind}-problems`}
            title={`Problems saving ${PERSONAL_LABELS[item.kind]}`}
            items={item.problems}
            keyFor={(problem, index) => `${item.kind}-${index}-${problem}`}
            renderItem={(problem) => problem}
          />
        ))}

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

        {leftOutPersonal.length > 0 ? (
          <ReportGroup
            title="You left these out"
            items={leftOutPersonal}
            keyFor={(kind) => kind}
            renderItem={(kind) => PERSONAL_LABELS[kind]}
          />
        ) : null}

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
