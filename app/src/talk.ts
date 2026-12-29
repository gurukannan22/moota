import { useEffect, useState } from "react";
import type { PersonalKind } from "./api";
import type { FlowState } from "./flow";
import type { MascotPose } from "./parts/Mascot";
import { TALK, type Stage } from "./words";
import { hasSomethingLeft } from "./report";

export const JUST_CONNECTED_MS = 1600;

const PERSONAL_STAGES = {
  messages: "savingMessages",
  contacts: "savingContacts",
  calls: "savingCalls",
  calendar: "savingCalendar",
} as const satisfies Record<PersonalKind, Stage>;

/** Matches the poses in `TALK`, for "keep" stages such as pausing. */
const PERSONAL_POSES = {
  messages: "chats",
  contacts: "contacts",
  calls: "contacts",
  calendar: "documents",
} as const satisfies Record<PersonalKind, MascotPose>;

export interface Talk {
  stage: Stage;
  pose: MascotPose;
  lines: readonly [string, ...string[]];
}

export function stageOf(state: FlowState, justConnected: boolean): Stage {
  switch (state.step) {
    case "connect":
      if (state.download !== null) {
        return "fetchingTool";
      }
      if (state.status?.state === "unauthorized") {
        return "allow";
      }
      if (state.status?.state === "offline") {
        return "offline";
      }
      if (state.error !== null) {
        return state.error.during === "scan" ? "scanProblem" : "connectProblem";
      }
      if (state.status === null || state.status.state === "ready") {
        return "starting";
      }
      return state.status.state === "noTool"
        ? "toolNeeded"
        : state.status.state;
    case "scanning":
      return justConnected ? "connected" : "looking";
    case "ready": {
      const hasFiles = state.scan.kinds.some((item) => item.files > 0);
      return hasFiles ? "ready" : "nothingFound";
    }
    case "copying":
      if (state.pausing) {
        return "pausing";
      }
      if (state.progress === null) {
        return "workingOut";
      }
      if (state.progress.personal !== undefined) {
        return PERSONAL_STAGES[state.progress.personal.kind];
      }
      return state.progress.kind;
    case "paused":
      return "paused";
    case "unplugged":
      return state.status?.state === "unauthorized"
        ? "allowAgain"
        : "unplugged";
    case "finished": {
      if (!state.report.finished) {
        return "notFinished";
      }
      if (hasSomethingLeft(state.report)) {
        return "someLeft";
      }
      if (state.report.copied === 0 && state.report.alreadyHad > 0 && !state.report.personal.some((item) => (item.saved ?? 0) > 0)) {
        return "nothingNew";
      }
      if (state.report.copied === 0 && state.report.alreadyHad === 0 && !state.report.personal.some((item) => (item.saved ?? 0) > 0)) {
        return "nothingFound";
      }
      return "allPacked";
    }
    case "problem":
      return "backupProblem";
  }
}

export function poseOf(state: FlowState, stage: Stage): MascotPose {
  const pose = TALK[stage].pose;
  if (pose !== "keep") {
    return pose;
  }
  if (state.step === "copying" && state.progress !== null) {
    if (state.progress.personal !== undefined) {
      return PERSONAL_POSES[state.progress.personal.kind];
    }
    return state.progress.kind;
  }
  return "looking";
}

export function useJustConnected(state: FlowState): boolean {
  const [past, setPast] = useState<FlowState | null>(null);

  useEffect(() => {
    if (state.step !== "scanning") {
      return;
    }
    const timer = setTimeout(() => {
      setPast(state);
    }, JUST_CONNECTED_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [state]);

  return state.step === "scanning" && past !== state;
}
