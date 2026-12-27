import type { Talk } from "../talk";
import { Bubble } from "./Bubble";
import { Mascot } from "./Mascot";
import styles from "./Greeting.module.css";

export interface GreetingProps {
  talk: Talk;
}

export function Greeting({ talk }: GreetingProps) {
  return (
    <div className={styles.greeting}>
      <Mascot pose={talk.pose} size={220} />
      <div className={styles.bubble}>
        <Bubble stage={talk.stage} lines={talk.lines} tail="left" />
      </div>
    </div>
  );
}
