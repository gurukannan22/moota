import { useCallback, useEffect, useLayoutEffect, useReducer, useRef, useState } from "react";
import {
  toAppError,
  type Api,
  type AppError,
  type BackupReport,
  type Destination,
  type Kind,
  type PersonalKind,
  type PhoneInfo,
  type PhoneStatus,
  type Progress,
  type ScanResult,
  type ToolProgress,
  type UnlistenFn,
} from "./api";

const POLL_DELAY_MS = 1500;

export type DownloadState =
  | { doneBytes: number; totalBytes: number | null }
  | "starting"
  | null;

export type ConnectError = AppError & {
  during: "status" | "download" | "scan";
};

export type FlowState =
  | {
      step: "connect";
      status: PhoneStatus | null;
      error: ConnectError | null;
      download: DownloadState;
    }
  | {
      step: "scanning";
      phone: PhoneInfo;
    }
  | {
      step: "ready";
      phone: PhoneInfo;
      scan: ScanResult;
      destination: Destination;
      selected: Kind[];
      selectedPersonal: PersonalKind[];
      error: AppError | null;
    }
  | {
      step: "copying";
      phone: PhoneInfo;
      folder: string;
      kinds: Kind[];
      personal: PersonalKind[];
      progress: Progress | null;
      pausing: boolean;
    }
  | {
      step: "paused";
      phone: PhoneInfo;
      folder: string;
      kinds: Kind[];
      personal: PersonalKind[];
      progress: Progress | null;
    }
  | {
      step: "unplugged";
      phone: PhoneInfo;
      folder: string;
      kinds: Kind[];
      personal: PersonalKind[];
      progress: Progress | null;
      status: PhoneStatus | null;
    }
  | {
      step: "finished";
      phone: PhoneInfo;
      report: BackupReport;
    }
  | {
      step: "problem";
      phone: PhoneInfo;
      folder: string;
      kinds: Kind[];
      personal: PersonalKind[];
      error: AppError;
    };

export type FlowAction =
  | { type: "statusUpdated"; status: PhoneStatus; clearError?: boolean }
  | { type: "connectError"; error: AppError }
  | { type: "connectErrorCleared" }
  | { type: "downloadStarted" }
  | { type: "toolProgress"; progress: ToolProgress }
  | { type: "downloadEnded"; error: AppError | null }
  | { type: "scanStarted"; phone: PhoneInfo }
  | { type: "scanSucceeded"; scan: ScanResult; destination: Destination }
  | { type: "scanFailed"; error: AppError | null }
  | { type: "toggleKind"; kind: Kind }
  | { type: "togglePersonalKind"; kind: PersonalKind }
  | { type: "destinationChanged"; destination: Destination }
  | { type: "readyError"; error: AppError }
  | {
      type: "backupStarted";
      phone: PhoneInfo;
      folder: string;
      kinds: Kind[];
      personal: PersonalKind[];
      progress: Progress | null;
    }
  | { type: "progress"; progress: Progress }
  | { type: "pauseRequested" }
  | { type: "pauseFailed" }
  | { type: "backupFinished"; report: BackupReport }
  | { type: "backupStopped" }
  | { type: "backupUnplugged" }
  | { type: "backupFailed"; error: AppError }
  | { type: "startOver" };

export const initialFlowState: FlowState = {
  step: "connect",
  status: null,
  error: null,
  download: null,
};

export function reduceFlow(state: FlowState, action: FlowAction): FlowState {
  switch (action.type) {
    case "statusUpdated":
      if (state.step === "unplugged") {
        return { ...state, status: action.status };
      }
      if (state.step !== "connect") {
        return state;
      }
      return {
        ...state,
        status: action.status,
        error: action.clearError ? null : state.error,
      };
    case "connectError":
      if (state.step !== "connect") {
        return state;
      }
      // Never touch download state on a transient poll error.
      return { ...state, error: { ...action.error, during: "status" } };
    case "connectErrorCleared":
      if (state.step !== "connect") {
        return state;
      }
      return { ...state, error: null };
    case "downloadStarted":
      if (state.step !== "connect") {
        return state;
      }
      return { ...state, error: null, download: "starting" };
    case "toolProgress":
      if (state.step !== "connect" || state.download === null) {
        return state;
      }
      return { ...state, download: action.progress };
    case "downloadEnded":
      if (state.step !== "connect") {
        return state;
      }
      return {
        ...state,
        download: null,
        error:
          action.error === null
            ? null
            : { ...action.error, during: "download" },
      };
    case "scanStarted":
      if (state.step !== "connect") {
        return state;
      }
      return { step: "scanning", phone: action.phone };
    case "scanSucceeded":
      if (state.step !== "scanning") {
        return state;
      }
      return {
        step: "ready",
        phone: action.scan.phone,
        scan: action.scan,
        destination: action.destination,
        selected: action.scan.kinds
          .filter((item) => item.files > 0)
          .map((item) => item.kind),
        selectedPersonal: ["messages", "contacts", "calls", "calendar"],
        error: null,
      };
    case "scanFailed":
      if (state.step !== "scanning") {
        return state;
      }
      return {
        step: "connect",
        status: action.error === null ? { state: "noPhone" } : null,
        error:
          action.error === null ? null : { ...action.error, during: "scan" },
        download: null,
      };
    case "toggleKind": {
      if (state.step !== "ready") {
        return state;
      }
      const hasKind = state.selected.includes(action.kind);
      const selected = hasKind
        ? state.selected.filter((k) => k !== action.kind)
        : [...state.selected, action.kind];
      return { ...state, selected, error: null };
    }
    case "togglePersonalKind": {
      if (state.step !== "ready") return state;
      const current = state.selectedPersonal;
      const selectedPersonal = current.includes(action.kind)
        ? current.filter((kind) => kind !== action.kind)
        : [...current, action.kind];
      return { ...state, selectedPersonal, error: null };
    }
    case "destinationChanged":
      if (state.step !== "ready") {
        return state;
      }
      return { ...state, destination: action.destination, error: null };
    case "readyError":
      if (state.step !== "ready") {
        return state;
      }
      return { ...state, error: action.error };
    case "backupStarted":
      if (
        state.step !== "ready" &&
        state.step !== "paused" &&
        state.step !== "unplugged" &&
        state.step !== "problem"
      ) {
        return state;
      }
      return {
        step: "copying",
        phone: action.phone,
        folder: action.folder,
        kinds: action.kinds,
        personal: action.personal,
        progress: action.progress,
        pausing: false,
      };
    case "progress":
      if (state.step !== "copying") {
        return state;
      }
      return { ...state, progress: action.progress };
    case "pauseRequested":
      if (state.step !== "copying") {
        return state;
      }
      return { ...state, pausing: true };
    case "pauseFailed":
      if (state.step !== "copying") {
        return state;
      }
      return { ...state, pausing: false };
    case "backupFinished":
      if (state.step !== "copying") {
        return state;
      }
      return { step: "finished", phone: state.phone, report: action.report };
    case "backupStopped":
      if (state.step !== "copying") {
        return state;
      }
      return {
        step: "paused",
        phone: state.phone,
        folder: state.folder,
        kinds: state.kinds,
        personal: state.personal,
        progress: state.progress,
      };
    case "backupUnplugged":
      if (state.step !== "copying") {
        return state;
      }
      return {
        step: "unplugged",
        phone: state.phone,
        folder: state.folder,
        kinds: state.kinds,
        personal: state.personal,
        progress: state.progress,
        status: null,
      };
    case "backupFailed":
      if (state.step !== "copying") {
        return state;
      }
      return {
        step: "problem",
        phone: state.phone,
        folder: state.folder,
        kinds: state.kinds,
        personal: state.personal,
        error: action.error,
      };
    case "startOver":
      return initialFlowState;
  }
}

function isSameSerialReady(status: PhoneStatus, serial: string): boolean {
  if (status.state === "ready") {
    return status.phone.serial === serial;
  }
  if (status.state === "several") {
    return status.phones.some((phone) => phone.serial === serial && phone.ready);
  }
  return false;
}

type InFlightKind = "scan" | "backup" | "download" | null;
type ErrorSource = "poll" | "action" | null;

interface PollTrigger {
  id: number;
  immediate: boolean;
}

export interface BackupFlow {
  state: FlowState;
  choosePhone: (serial: string) => void;
  downloadTool: () => void;
  stopDownload: () => void;
  toggleKind: (kind: Kind) => void;
  togglePersonalKind: (kind: PersonalKind) => void;
  chooseFolder: () => void;
  startBackup: () => void;
  pause: () => void;
  resume: () => void;
  tryAgain: () => void;
  startOver: () => void;
}

export function useBackupFlow(api: Api): BackupFlow {
  const [state, dispatch] = useReducer(reduceFlow, initialFlowState);
  const [pollTrigger, setPollTrigger] = useState<PollTrigger>({
    id: 0,
    immediate: true,
  });
  const stateRef = useRef<FlowState>(state);
  const mountedRef = useRef(false);
  const opTokenRef = useRef(0);
  const inFlightRef = useRef<InFlightKind>(null);
  const errorSourceRef = useRef<ErrorSource>(null);
  const blockedSerialRef = useRef<string | null>(null);
  const pauseRequestedRef = useRef(false);
  const pauseSentRef = useRef(false);

  // Before the paint, so a quick click never acts on the state of the last screen.
  useLayoutEffect(() => {
    stateRef.current = state;
  }, [state]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      opTokenRef.current += 1;
      inFlightRef.current = null;
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    const unlisteners: UnlistenFn[] = [];

    const register = (promise: Promise<UnlistenFn>) => {
      void promise
        .then((unlisten) => {
          if (cancelled) {
            unlisten();
          } else {
            unlisteners.push(unlisten);
          }
        })
        .catch(() => {
          // If listening fails, polling and command results still drive the flow.
        });
    };

    register(
      api.onProgress((progress) => {
        if (!cancelled) {
          dispatch({ type: "progress", progress });
        }
      }),
    );
    register(
      api.onToolProgress((progress) => {
        if (!cancelled) {
          dispatch({ type: "toolProgress", progress });
        }
      }),
    );

    return () => {
      cancelled = true;
      for (const unlisten of unlisteners) {
        unlisten();
      }
    };
  }, [api]);

  const restartPollingDelayed = useCallback(() => {
    setPollTrigger((prev) => ({ id: prev.id + 1, immediate: false }));
  }, []);

  const beginScan = useCallback(
    (phone: PhoneInfo) => {
      if (inFlightRef.current !== null) {
        return;
      }
      inFlightRef.current = "scan";
      errorSourceRef.current = null;
      const token = ++opTokenRef.current;
      dispatch({ type: "scanStarted", phone });
      void api
        .scanPhone(phone.serial)
        .then(async (scan) => {
          if (!mountedRef.current || opTokenRef.current !== token) {
            return;
          }
          const destination = await api.suggestFolder(
            scan.phone.serial,
            scan.phone.model,
          );
          if (!mountedRef.current || opTokenRef.current !== token) {
            return;
          }
          inFlightRef.current = null;
          blockedSerialRef.current = null;
          errorSourceRef.current = null;
          dispatch({ type: "scanSucceeded", scan, destination });
        })
        .catch((rawErr: unknown) => {
          if (!mountedRef.current || opTokenRef.current !== token) {
            return;
          }
          inFlightRef.current = null;
          const error = toAppError(rawErr);
          if (error.code === "unplugged") {
            blockedSerialRef.current = null;
            errorSourceRef.current = null;
            dispatch({ type: "scanFailed", error: null });
          } else {
            blockedSerialRef.current = phone.serial;
            errorSourceRef.current = "action";
            dispatch({ type: "scanFailed", error });
          }
          restartPollingDelayed();
        });
    },
    [api, restartPollingDelayed],
  );

  const beginBackup = useCallback(
    (
      phone: PhoneInfo,
      folder: string,
      kinds: Kind[],
      personal: PersonalKind[],
      progress: Progress | null,
    ) => {
      if (inFlightRef.current !== null) {
        return;
      }
      if (kinds.length === 0 && personal.length === 0) {
        dispatch({
          type: "readyError",
          error: {
            code: "badInput",
            message: "Choose at least one kind to back up.",
          },
        });
        return;
      }
      inFlightRef.current = "backup";
      const token = ++opTokenRef.current;
      pauseRequestedRef.current = false;
      pauseSentRef.current = false;
      dispatch({ type: "backupStarted", phone, folder, kinds, personal, progress });
      void api
        .startBackup(phone.serial, folder, { kinds, personal })
        .then((report) => {
          if (!mountedRef.current || opTokenRef.current !== token) {
            return;
          }
          inFlightRef.current = null;
          pauseRequestedRef.current = false;
          pauseSentRef.current = false;
          dispatch({ type: "backupFinished", report });
        })
        .catch((rawErr: unknown) => {
          if (!mountedRef.current || opTokenRef.current !== token) {
            return;
          }
          inFlightRef.current = null;
          const error = toAppError(rawErr);
          const askedToPause = pauseRequestedRef.current;
          pauseRequestedRef.current = false;
          pauseSentRef.current = false;
          if (
            askedToPause &&
            (error.code === "stopped" || error.code === "unplugged")
          ) {
            dispatch({ type: "backupStopped" });
          } else if (error.code === "unplugged") {
            dispatch({ type: "backupUnplugged" });
            restartPollingDelayed();
          } else {
            dispatch({ type: "backupFailed", error });
          }
        });
    },
    [api, restartPollingDelayed],
  );

  useEffect(() => {
    if (state.step !== "connect" && state.step !== "unplugged") {
      return;
    }
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const schedule = () => {
      if (cancelled) {
        return;
      }
      timer = setTimeout(() => {
        timer = null;
        poll();
      }, POLL_DELAY_MS);
    };

    const poll = () => {
      if (cancelled) {
        return;
      }
      void api
        .phoneStatus()
        .then((status) => {
          if (cancelled) {
            return;
          }
          const current = stateRef.current;
          if (current.step === "connect") {
            const phoneGone =
              status.state === "noPhone" ||
              status.state === "unauthorized" ||
              status.state === "offline";
            if (phoneGone) {
              blockedSerialRef.current = null;
            } else if (status.state === "several") {
              const blocked = blockedSerialRef.current;
              if (
                blocked !== null &&
                !status.phones.some((p) => p.serial === blocked && p.ready)
              ) {
                blockedSerialRef.current = null;
              }
            }
            const clearError =
              errorSourceRef.current === "poll" ||
              (errorSourceRef.current === "action" &&
                status.state === "noPhone");
            if (clearError) {
              errorSourceRef.current = null;
            }
            dispatch({ type: "statusUpdated", status, clearError });
            if (
              status.state === "ready" &&
              current.download === null &&
              inFlightRef.current === null &&
              blockedSerialRef.current !== status.phone.serial
            ) {
              beginScan(status.phone);
              return;
            }
            schedule();
          } else if (current.step === "unplugged") {
            dispatch({ type: "statusUpdated", status });
            if (
              inFlightRef.current === null &&
              isSameSerialReady(status, current.phone.serial)
            ) {
              beginBackup(
                current.phone,
                current.folder,
                current.kinds,
                current.personal,
                current.progress,
              );
              return;
            }
            schedule();
          }
        })
        .catch((rawErr: unknown) => {
          if (cancelled) {
            return;
          }
          const current = stateRef.current;
          if (current.step === "connect" && errorSourceRef.current !== "action") {
            errorSourceRef.current = "poll";
            dispatch({ type: "connectError", error: toAppError(rawErr) });
          }
          schedule();
        });
    };

    if (pollTrigger.immediate) {
      poll();
    } else {
      schedule();
    }

    return () => {
      cancelled = true;
      if (timer !== null) {
        clearTimeout(timer);
      }
    };
  }, [api, state.step, pollTrigger, beginScan, beginBackup]);

  const choosePhone = useCallback(
    (serial: string) => {
      const current = stateRef.current;
      if (
        inFlightRef.current !== null ||
        current.step !== "connect" ||
        current.download !== null ||
        current.status?.state !== "several"
      ) {
        return;
      }
      const match = current.status.phones.find(
        (phone) => phone.serial === serial && phone.ready,
      );
      if (!match) {
        return;
      }
      blockedSerialRef.current = null;
      beginScan({ serial: match.serial, model: match.model });
    },
    [beginScan],
  );

  const downloadTool = useCallback(() => {
    const current = stateRef.current;
    if (
      inFlightRef.current !== null ||
      current.step !== "connect" ||
      current.download !== null
    ) {
      return;
    }
    inFlightRef.current = "download";
    errorSourceRef.current = null;
    const token = ++opTokenRef.current;
    dispatch({ type: "downloadStarted" });
    void api
      .downloadTool()
      .then(() => {
        if (!mountedRef.current || opTokenRef.current !== token) {
          return;
        }
        inFlightRef.current = null;
        errorSourceRef.current = null;
        dispatch({ type: "downloadEnded", error: null });
      })
      .catch((rawErr: unknown) => {
        if (!mountedRef.current || opTokenRef.current !== token) {
          return;
        }
        inFlightRef.current = null;
        const error = toAppError(rawErr);
        if (error.code === "stopped") {
          errorSourceRef.current = null;
          dispatch({ type: "downloadEnded", error: null });
        } else {
          errorSourceRef.current = "action";
          dispatch({ type: "downloadEnded", error });
        }
      });
  }, [api]);

  const stopDownload = useCallback(() => {
    const current = stateRef.current;
    if (current.step !== "connect" || current.download === null) {
      return;
    }
    void api.stopJob().catch(() => {
      // If stopping fails, the download promise still settles and updates state.
    });
  }, [api]);

  const toggleKind = useCallback((kind: Kind) => {
    dispatch({ type: "toggleKind", kind });
  }, []);

  const togglePersonalKind = useCallback((kind: PersonalKind) => {
    dispatch({ type: "togglePersonalKind", kind });
  }, []);

  const chooseFolder = useCallback(() => {
    const current = stateRef.current;
    if (current.step !== "ready") {
      return;
    }
    const token = opTokenRef.current;
    void api
      .chooseFolder()
      .then(async (picked) => {
        if (
          picked === null ||
          !mountedRef.current ||
          opTokenRef.current !== token ||
          stateRef.current.step !== "ready"
        ) {
          return;
        }
        const destination = await api.checkFolder(picked);
        if (
          !mountedRef.current ||
          opTokenRef.current !== token ||
          stateRef.current.step !== "ready"
        ) {
          return;
        }
        dispatch({ type: "destinationChanged", destination });
      })
      .catch((rawErr: unknown) => {
        if (
          !mountedRef.current ||
          opTokenRef.current !== token ||
          stateRef.current.step !== "ready"
        ) {
          return;
        }
        dispatch({ type: "readyError", error: toAppError(rawErr) });
      });
  }, [api]);

  const startBackup = useCallback(() => {
    const current = stateRef.current;
    if (current.step !== "ready") {
      return;
    }
    beginBackup(
      current.phone,
      current.destination.folder,
      current.selected,
      current.selectedPersonal,
      null,
    );
  }, [beginBackup]);

  const pause = useCallback(() => {
    const current = stateRef.current;
    if (current.step !== "copying" || pauseSentRef.current) {
      return;
    }
    const token = opTokenRef.current;
    pauseRequestedRef.current = true;
    pauseSentRef.current = true;
    dispatch({ type: "pauseRequested" });
    void api.stopJob().catch(() => {
      if (!mountedRef.current || opTokenRef.current !== token) {
        return;
      }
      pauseRequestedRef.current = false;
      pauseSentRef.current = false;
      dispatch({ type: "pauseFailed" });
    });
  }, [api]);

  const resume = useCallback(() => {
    const current = stateRef.current;
    if (current.step !== "paused") {
      return;
    }
    beginBackup(current.phone, current.folder, current.kinds, current.personal, current.progress);
  }, [beginBackup]);

  const tryAgain = useCallback(() => {
    const current = stateRef.current;
    if (current.step === "connect") {
      blockedSerialRef.current = null;
      errorSourceRef.current = null;
      if (
        current.status?.state === "ready" &&
        current.download === null &&
        inFlightRef.current === null
      ) {
        beginScan(current.status.phone);
      } else if (current.status !== null) {
        dispatch({ type: "statusUpdated", status: current.status, clearError: true });
      } else {
        dispatch({ type: "connectErrorCleared" });
        setPollTrigger((prev) => ({ id: prev.id + 1, immediate: true }));
      }
    } else if (current.step === "problem") {
      beginBackup(current.phone, current.folder, current.kinds, current.personal, null);
    }
  }, [beginScan, beginBackup]);

  const startOver = useCallback(() => {
    if (inFlightRef.current !== null) {
      return;
    }
    const current = stateRef.current;
    if (
      current.step === "copying" ||
      current.step === "scanning" ||
      (current.step === "connect" && current.download !== null)
    ) {
      return;
    }
    opTokenRef.current += 1;
    blockedSerialRef.current = null;
    errorSourceRef.current = null;
    pauseRequestedRef.current = false;
    pauseSentRef.current = false;
    dispatch({ type: "startOver" });
    setPollTrigger((prev) => ({ id: prev.id + 1, immediate: true }));
  }, []);

  return {
    state,
    choosePhone,
    downloadTool,
    stopDownload,
    toggleKind,
    togglePersonalKind,
    chooseFolder,
    startBackup,
    pause,
    resume,
    tryAgain,
    startOver,
  };
}
