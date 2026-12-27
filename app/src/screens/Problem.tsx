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
        <div className={styles.center}>
          <Mascot pose="paused" size={220} />
          <h1 tabIndex={-1}>The backup stopped</h1>
          <p className={styles.message} role="alert">
            {error.message}
          </p>
          <p className={styles.note}>What was already copied is safe.</p>
          <div className={styles.actions}>
            <Button variant="primary" onClick={onTryAgain}>
              Try again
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
