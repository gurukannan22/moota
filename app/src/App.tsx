import { useCallback, useEffect, useRef } from "react";
import { api as realApi, toAppError, type Api } from "./api";
import { useBackupFlow, type FlowState } from "./flow";
import { CloseDialog } from "./parts/CloseDialog";
import { Connect } from "./screens/Connect";
import { Copying } from "./screens/Copying";
import { Finished, finishedHeading } from "./screens/Finished";
import { Problem } from "./screens/Problem";
import { Ready } from "./screens/Ready";
import { poseOf, stageOf, useJustConnected, type Talk } from "./talk";
import { percent, talkLines } from "./words";

export interface AppProps {
  api?: Api;
}

function getLiveMessage(state: FlowState): string {
  switch (state.step) {
    case "connect":
      if (state.download !== null) {
        return "Downloading Google's tool";
      }
      if (state.status?.state === "unauthorized") {
        return "Tap Allow on your phone";
      }
      return "Connect your phone";
    case "scanning":
      return "Looking through your phone";
    case "ready":
      return state.phone.model !== null
        ? `Ready to back up ${state.phone.model}`
        : "Ready to back up your phone";
    case "copying": {
      if (state.pausing) {
        return "Pausing";
      }
      if (state.progress === null) {
        return "Getting ready";
      }
      if (state.progress.totalBytes <= 0) {
        return "Copying files";
      }
      const bucket =
        Math.floor(
          percent(state.progress.doneBytes, state.progress.totalBytes) / 10,
        ) * 10;
      return bucket === 0 ? "Copying files" : `${bucket} percent done`;
    }
    case "paused":
      return "Paused";
    case "unplugged":
      return state.status?.state === "unauthorized"
        ? "Tap Allow on your phone"
        : "The cable came out";
    case "finished":
      return finishedHeading(state.report);
    case "problem":
      return "The backup stopped";
  }
}

export function App({ api = realApi }: AppProps) {
  const flow = useBackupFlow(api);
  const { state } = flow;
  const mainRef = useRef<HTMLElement | null>(null);
  const hasMountedRef = useRef(false);
  const prevStepRef = useRef<FlowState["step"]>(state.step);

  useEffect(() => {
    if (!hasMountedRef.current) {
      hasMountedRef.current = true;
      prevStepRef.current = state.step;
      return;
    }
    if (prevStepRef.current !== state.step) {
      prevStepRef.current = state.step;
      const heading = mainRef.current?.querySelector("h1");
      if (heading instanceof HTMLElement) {
        heading.focus();
      }
    }
  }, [state.step]);

  const handleStopAndClose = useCallback(async (): Promise<string | null> => {
    try {
      await api.stopAndClose();
      return null;
    } catch (err: unknown) {
      return toAppError(err).message;
    }
  }, [api]);

  const handleOpenFolder = useCallback(async (): Promise<string | null> => {
    try {
      await api.openBackupFolder();
      return null;
    } catch (err: unknown) {
      return toAppError(err).message;
    }
  }, [api]);

  const liveMessage = getLiveMessage(state);
  const justConnected = useJustConnected(state);
  const stage = stageOf(state, justConnected);
  const pose = poseOf(state, stage);
  const lines = talkLines(stage, {
    model:
      state.step === "scanning" || state.step === "ready"
        ? state.phone.model
        : null,
    files: state.step === "ready" ? state.scan.files : 0,
  });
  const talk: Talk = { stage, pose, lines };

  return (
    <div className="app">
      <div
        className="srOnly"
        role="status"
        aria-live="polite"
        aria-atomic="true"
      >
        {liveMessage}
      </div>
      <div
        className="srOnly"
        role="status"
        aria-live="polite"
        aria-atomic="true"
        data-testid="moota-says"
      >
        {lines[0]}
      </div>
      <main className="main" ref={mainRef}>
        {state.step === "connect" ? (
          <Connect
            step="connect"
            status={state.status}
            error={state.error}
            download={state.download}
            talk={talk}
            onChoosePhone={flow.choosePhone}
            onDownloadTool={flow.downloadTool}
            onStopDownload={flow.stopDownload}
            onTryAgain={flow.tryAgain}
          />
        ) : state.step === "scanning" ? (
          <Connect step="scanning" phone={state.phone} talk={talk} />
        ) : state.step === "ready" ? (
          <Ready
            phone={state.phone}
            scan={state.scan}
            destination={state.destination}
            selected={state.selected}
            selectedPersonal={state.selectedPersonal}
            error={state.error}
            talk={talk}
            onToggleKind={flow.toggleKind}
            onTogglePersonalKind={flow.togglePersonalKind}
            onChooseFolder={flow.chooseFolder}
            onStartBackup={flow.startBackup}
          />
        ) : state.step === "copying" ||
          state.step === "paused" ||
          state.step === "unplugged" ? (
          <Copying
            state={state}
            talk={talk}
            onPause={flow.pause}
            onResume={flow.resume}
            onStartOver={flow.startOver}
          />
        ) : state.step === "finished" ? (
          <Finished
            report={state.report}
            talk={talk}
            onOpenFolder={handleOpenFolder}
            onStartOver={flow.startOver}
          />
        ) : (
          <Problem
            error={state.error}
            talk={talk}
            onTryAgain={flow.tryAgain}
            onStartOver={flow.startOver}
          />
        )}
      </main>
      <CloseDialog
        backupRunning={state.step === "copying"}
        onCloseAsked={api.onCloseAsked}
        onStopAndClose={handleStopAndClose}
      />
    </div>
  );
}

export default App;
