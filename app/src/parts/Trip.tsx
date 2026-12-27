import { Mascot, type MascotPose } from "./Mascot";
import styles from "./Trip.module.css";

export type TripMode = "preparing" | "running" | "paused" | "unplugged";

export interface TripProps {
  mode: TripMode;
  pose: MascotPose;
  label: string;
  value?: number;
}

export function Trip({ mode, pose, label, value }: TripProps) {
  const clamped =
    value === undefined ? undefined : Math.max(0, Math.min(100, value));
  const isUnplugged = mode === "unplugged";
  const runnerClass = `${styles.runner} ${styles[mode]}`;
  const cableClass = isUnplugged
    ? `${styles.cableArea} ${styles.cableAreaUnplugged}`
    : styles.cableArea;
  const trackClass = isUnplugged
    ? `${styles.track} ${styles.trackUnplugged}`
    : styles.track;

  return (
    <div className={styles.scene} data-mode={mode}>
      <div className={styles.lane}>
        <div className={runnerClass}>
          <Mascot pose={pose} size={220} />
        </div>
      </div>

      <div className={styles.groundRow}>
        <svg
          className={styles.phone}
          viewBox="0 0 56 88"
          width="56"
          height="88"
          aria-hidden="true"
        >
          <rect
            x="2"
            y="2"
            width="52"
            height="84"
            rx="10"
            fill="var(--surface)"
            stroke="var(--ink)"
            strokeWidth="2.5"
          />
          <rect
            x="7"
            y="12"
            width="42"
            height="62"
            rx="4"
            fill="var(--teal-tint)"
          />
          <rect
            x="21"
            y="6"
            width="14"
            height="3"
            rx="1.5"
            fill="var(--muted)"
          />
          <circle cx="28" cy="80" r="2.5" fill="var(--muted)" />
        </svg>

        <div className={cableClass}>
          {isUnplugged ? (
            <svg
              className={styles.plug}
              viewBox="0 0 20 18"
              width="20"
              height="18"
              aria-hidden="true"
            >
              <rect x="0" y="4" width="6" height="3" rx="1" fill="var(--muted)" />
              <rect x="0" y="11" width="6" height="3" rx="1" fill="var(--muted)" />
              <rect x="6" y="2" width="14" height="14" rx="3" fill="var(--ink)" />
            </svg>
          ) : null}
          <div
            className={trackClass}
            role="progressbar"
            aria-label={label}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={clamped}
          >
            {clamped !== undefined ? (
              <div
                className={styles.fill}
                style={{ transform: `scaleX(${clamped / 100})` }}
              />
            ) : null}
          </div>
        </div>

        <svg
          className={styles.laptop}
          viewBox="0 0 120 76"
          width="120"
          height="76"
          aria-hidden="true"
        >
          <rect
            x="14"
            y="4"
            width="92"
            height="58"
            rx="7"
            fill="var(--surface)"
            stroke="var(--ink)"
            strokeWidth="2.5"
          />
          <rect
            x="20"
            y="10"
            width="80"
            height="46"
            rx="3"
            fill="var(--teal-tint)"
          />
          <circle cx="60" cy="7" r="1.5" fill="var(--muted)" />
          <path
            d="M4 62H116L112 73H8L4 62Z"
            fill="var(--track)"
            stroke="var(--ink)"
            strokeWidth="2.5"
            strokeLinejoin="round"
          />
        </svg>
      </div>
    </div>
  );
}
