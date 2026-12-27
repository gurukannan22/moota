import styles from "./ErrorNote.module.css";

export interface ErrorNoteProps {
  sentence: string;
  details: string | null;
}

export function ErrorNote({ sentence, details }: ErrorNoteProps) {
  return (
    <div className={styles.note}>
      <p className={styles.sentence} role="alert">
        {sentence}
      </p>
      {details !== null ? (
        <details className={styles.details}>
          <summary className={styles.summary}>Show details</summary>
          <pre className={styles.text}>{details}</pre>
        </details>
      ) : null}
    </div>
  );
}
