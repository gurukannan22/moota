import type { Kind } from "../api";
import chatsUrl from "../assets/mascot/moota-chats.svg";
import documentsUrl from "../assets/mascot/moota-documents.svg";
import doneUrl from "../assets/mascot/moota-done.svg";
import musicUrl from "../assets/mascot/moota-music.svg";
import otherUrl from "../assets/mascot/moota-other.svg";
import pausedUrl from "../assets/mascot/moota-paused.svg";
import photosUrl from "../assets/mascot/moota-photos.svg";
import readyUrl from "../assets/mascot/moota-ready.svg";
import unpluggedUrl from "../assets/mascot/moota-unplugged.svg";
import videosUrl from "../assets/mascot/moota-videos.svg";
import styles from "./Mascot.module.css";

export type MascotPose = "ready" | "paused" | "unplugged" | "done" | Kind;

export const MASCOT_URLS: Record<MascotPose, string> = {
  ready: readyUrl,
  paused: pausedUrl,
  unplugged: unpluggedUrl,
  done: doneUrl,
  photos: photosUrl,
  videos: videosUrl,
  music: musicUrl,
  documents: documentsUrl,
  chats: chatsUrl,
  other: otherUrl,
};

export interface MascotProps {
  pose: MascotPose;
}

export function Mascot({ pose }: MascotProps) {
  return (
    <div className={styles.frame}>
      <img
        className={styles.image}
        src={MASCOT_URLS[pose]}
        alt=""
        width={160}
        height={152}
        draggable={false}
      />
    </div>
  );
}
