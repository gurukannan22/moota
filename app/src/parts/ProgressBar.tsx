import styles from "./ProgressBar.module.css";

export interface ProgressBarProps {
  label: string;
  value?: number;
}

export function ProgressBar({ label, value }: ProgressBarProps) {
  const clamped =
    value === undefined ? undefined : Math.max(0, Math.min(100, value));

  return (
    <div
      className={styles.track}
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={clamped}
    >
      {clamped === undefined ? (
        <div className={styles.indeterminate} />
      ) : (
        <div className={styles.fill} style={{ width: `${clamped}%` }} />
      )}
    </div>
  );
}
