import type { AppError } from "../api";
import { Button } from "../parts/Button";
import { Mascot } from "../parts/Mascot";
import styles from "./Problem.module.css";

export interface ProblemProps {
  error: AppError;
  onTryAgain: () => void;
  onStartOver: () => void;
}

export function Problem({ error, onTryAgain, onStartOver }: ProblemProps) {
  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <Mascot pose="paused" />
        <h1 tabIndex={-1}>The backup stopped</h1>
        <p className={styles.message} role="alert">
          {error.message}
        </p>
        <p className={styles.note}>What was already copied is safe.</p>
      </div>
      <div className={styles.footer}>
        <Button variant="primary" onClick={onTryAgain}>
          Try again
        </Button>
        <Button variant="secondary" onClick={onStartOver}>
          Go back to the start
        </Button>
      </div>
    </section>
  );
}
