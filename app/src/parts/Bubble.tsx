import { useEffect, useState } from "react";
import type { Stage } from "../words";
import styles from "./Bubble.module.css";

const LINE_INTERVAL_MS = 7000;
const REDUCED_MOTION_QUERY = "(prefers-reduced-motion: reduce)";

export interface BubbleProps {
  stage: Stage;
  lines: readonly string[];
  tail: "left" | "down";
}

function readReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia(REDUCED_MOTION_QUERY).matches;
}

function useReducedMotion(): boolean {
  const [reduced, setReduced] = useState<boolean>(readReducedMotion);

  useEffect(() => {
    if (
      typeof window === "undefined" ||
      typeof window.matchMedia !== "function"
    ) {
      return;
    }
    const query = window.matchMedia(REDUCED_MOTION_QUERY);
    const handleChange = (event: MediaQueryListEvent) => {
      setReduced(event.matches);
    };
    if (typeof query.addEventListener === "function") {
      query.addEventListener("change", handleChange);
      return () => {
        query.removeEventListener("change", handleChange);
      };
    }
    return undefined;
  }, []);

  return reduced;
}

interface BubbleLinesProps {
  lines: readonly string[];
  reduced: boolean;
}

function BubbleLines({ lines, reduced }: BubbleLinesProps) {
  const [index, setIndex] = useState(0);
  const lineCount = lines.length;

  useEffect(() => {
    if (reduced || lineCount <= 1) {
      return;
    }
    const timer = setInterval(() => {
      setIndex((current) => (current + 1) % lineCount);
    }, LINE_INTERVAL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [reduced, lineCount]);

  const shownIndex = reduced || lineCount <= 1 ? 0 : index % lineCount;

  return (
    <div className={styles.lines}>
      {lines.map((line, i) => {
        const isCurrent = i === shownIndex;
        return (
          <span
            key={i}
            className={isCurrent ? `${styles.line} ${styles.current}` : styles.line}
            data-current={isCurrent ? "true" : undefined}
          >
            {line}
          </span>
        );
      })}
    </div>
  );
}

export function Bubble({ stage, lines, tail }: BubbleProps) {
  const reduced = useReducedMotion();
  const tailClass = tail === "left" ? styles.left : styles.down;

  return (
    <div className={`${styles.bubble} ${tailClass}`} aria-hidden="true">
      <BubbleLines key={stage} lines={lines} reduced={reduced} />
    </div>
  );
}
