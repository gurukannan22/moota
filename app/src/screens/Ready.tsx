import { useId } from "react";
import type {
  AppError,
  Destination,
  Kind,
  PersonalKind,
  PhoneInfo,
  ScanResult,
} from "../api";
import { Bubble } from "../parts/Bubble";
import { Button } from "../parts/Button";
import { ErrorNote } from "../parts/ErrorNote";
import { Mascot } from "../parts/Mascot";
import type { Talk } from "../talk";
import {
  errorWords,
  formatBytes,
  formatCount,
  formatWhen,
  kindName,
  placeName,
} from "../words";
import styles from "./Ready.module.css";

export interface ReadyProps {
  phone: PhoneInfo;
  scan: ScanResult;
  destination: Destination;
  selected: Kind[];
  selectedPersonal: PersonalKind[];
  error: AppError | null;
  talk: Talk;
  onToggleKind: (kind: Kind) => void;
  onTogglePersonalKind: (kind: PersonalKind) => void;
  onChooseFolder: () => void;
  onStartBackup: () => void;
}

const PERSONAL_KINDS: PersonalKind[] = ["messages", "contacts", "calls", "calendar"];

function formatKindCount(kind: Kind, count: number): string {
  switch (kind) {
    case "photos":
      return formatCount(count, "photo", "photos");
    case "videos":
      return formatCount(count, "video", "videos");
    case "music":
      return formatCount(count, "song", "songs");
    case "documents":
      return formatCount(count, "document", "documents");
    case "chats":
    case "other":
      return formatCount(count, "file", "files");
  }
}

export function Ready({
  phone,
  scan,
  destination,
  selected,
  selectedPersonal,
  error,
  talk,
  onToggleKind,
  onTogglePersonalKind,
  onChooseFolder,
  onStartBackup,
}: ReadyProps) {
  const hintId = useId();
  const available = scan.kinds.filter((item) => item.files > 0);
  const nothingFound = available.length === 0;
  const selectedSet = new Set(selected);
  const selectedBytes = available
    .filter((item) => selectedSet.has(item.kind))
    .reduce((sum, item) => sum + item.bytes, 0);
  const allSelected =
    available.every((item) => selectedSet.has(item.kind)) &&
    PERSONAL_KINDS.every((kind) => selectedPersonal.includes(kind));
  const noneSelected = selected.length === 0 && selectedPersonal.length === 0;
  const notEnoughSpace = !noneSelected && selectedBytes > destination.freeBytes;

  const headingText = phone.model
    ? `Ready to back up ${phone.model}`
    : "Ready to back up your phone";

  const lastBackup = destination.lastBackup;

  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <div className={styles.header}>
          <Mascot pose={talk.pose} />
          <div className={styles.headerText}>
            <h1 tabIndex={-1} className={styles.heading}>
              {headingText}
            </h1>
            <p className={styles.meta}>
              {formatCount(scan.files, "file", "files")} found (
              {formatBytes(scan.bytes)})
            </p>
            <div className={styles.bubbleWrap}>
              <Bubble stage={talk.stage} lines={talk.lines} tail="left" />
            </div>
          </div>
        </div>

        {nothingFound ? (
          <p id={hintId} className={styles.emptyState}>
            Moota found no files to back up on this phone.
          </p>
        ) : (
          <div className={styles.tiles}>
            {available.map((item) => (
              <label key={item.kind} className={styles.tile}>
                <input
                  type="checkbox"
                  className={styles.checkbox}
                  checked={selectedSet.has(item.kind)}
                  onChange={() => {
                    onToggleKind(item.kind);
                  }}
                />
                <span className={styles.tileText}>
                  <span className={styles.tileName}>{kindName(item.kind)}</span>
                  <span className={styles.tileMeta}>
                    {formatKindCount(item.kind, item.files)}
                  </span>
                  <span className={styles.tileSize}>
                    {formatBytes(item.bytes)}
                  </span>
                </span>
              </label>
            ))}
          </div>
        )}

        <h2 className={styles.personalHeading}>Personal information</h2>
        <p className={styles.personalNote}>Moota reads these from the phone and saves them in your backup folder.</p>
        <div className={styles.personalTiles} role="group" aria-label="Personal information">
          {([
            ["messages", "Messages"],
            ["contacts", "Contacts"],
            ["calls", "Call history"],
            ["calendar", "Calendar"],
          ] as const).map(([kind, label]) => (
            <label key={kind} className={styles.tile}>
              <input
                type="checkbox"
                className={styles.checkbox}
                checked={selectedPersonal.includes(kind)}
                onChange={() => onTogglePersonalKind(kind)}
              />
              <span className={styles.tileText}>
                <span className={styles.tileName}>{label}</span>
              </span>
            </label>
          ))}
        </div>

        <div className={styles.destination}>
          <div className={styles.destinationInfo}>
            <span className={styles.destinationLabel}>Save to</span>
            <p className={styles.folderPath}>{destination.folder}</p>
            <p className={styles.meta}>
              {formatBytes(destination.freeBytes)} free
            </p>
            {lastBackup !== null ? (
              <p className={styles.meta}>
                Last backup: {formatWhen(lastBackup.ended ?? lastBackup.started)}
                {lastBackup.finished ? "" : " (did not finish)"}
              </p>
            ) : null}
          </div>
          <Button variant="secondary" onClick={onChooseFolder}>
            Change folder
          </Button>
        </div>

        {error !== null ? (
          <ErrorNote {...errorWords(error, "ready")} />
        ) : null}

        {scan.skipped.length > 0 ? (
          <div className={styles.skippedNotice} role="status">
            <p>
              Moota could not read this storage, so it will not be in the
              backup:
            </p>
            <ul className={styles.pathList}>
              {scan.skipped.map((entry, index) => (
                <li key={`${entry}-${index}`}>{entry}</li>
              ))}
            </ul>
            <p>Unplug the phone and plug it in again to try once more.</p>
          </div>
        ) : null}

        {scan.refused.length > 0 ? (
          <details className={styles.details}>
            <summary className={styles.summary}>
              {scan.refused.length === 1
                ? "Android keeps 1 place private. It is not included."
                : `Android keeps ${formatCount(scan.refused.length, "place", "places")} private. They are not included.`}
            </summary>
            <ul className={styles.pathList}>
              {scan.refused.map((line, index) => (
                <li key={`${line}-${index}`}>{placeName(line)}</li>
              ))}
            </ul>
          </details>
        ) : null}
      </div>

      <div className={styles.footer}>
        <div className={styles.footerNote}>
          {noneSelected ? (
            <p id={hintId}>Choose at least one kind to back up.</p>
          ) : notEnoughSpace ? (
            <p className={styles.warning}>
              There may not be enough free space for everything selected. Files
              already copied will not need more room.
            </p>
          ) : null}
        </div>
        <Button
          variant="primary"
          disabled={noneSelected}
          aria-describedby={noneSelected ? hintId : undefined}
          onClick={onStartBackup}
        >
          {allSelected ? "Back up everything" : "Back up selected"}
        </Button>
      </div>
    </section>
  );
}
