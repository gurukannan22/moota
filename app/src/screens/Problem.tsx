import type { AppError } from "../api";
import { Button } from "../parts/Button";
import { ErrorNote } from "../parts/ErrorNote";
import { Greeting } from "../parts/Greeting";
import type { Talk } from "../talk";
import { errorWords } from "../words";
import styles from "./Problem.module.css";

export interface ProblemProps {
  error: AppError;
  talk: Talk;
  onTryAgain: () => void;
  onStartOver: () => void;
}

export function Problem({ error, talk, onTryAgain, onStartOver }: ProblemProps) {
  return (
    <section className={styles.screen}>
      <div className={styles.body}>
        <div className={styles.center}>
          <Greeting talk={talk} />
          <h1 tabIndex={-1}>The backup stopped</h1>
          <div className={styles.errorWrap}>
            <ErrorNote {...errorWords(error, "backup")} />
          </div>
          <p className={styles.note}>Files already in the backup will not be copied again.</p>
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
