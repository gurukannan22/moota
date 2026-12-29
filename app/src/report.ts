import type { BackupReport, PersonalKind } from "./api";

const PERSONAL_KINDS: readonly PersonalKind[] = [
  "messages",
  "contacts",
  "calls",
  "calendar",
];

export function hasFileProblems(report: BackupReport): boolean {
  return (
    report.failed.length > 0 ||
    report.refused.length > 0 ||
    report.skipped.length > 0 ||
    report.leftOut.length > 0
  );
}

export function hasSomethingLeft(report: BackupReport): boolean {
  if (hasFileProblems(report) || report.personalLeftOut.length > 0) {
    return true;
  }
  return PERSONAL_KINDS.some((kind) => {
    const result = report.personal.find((item) => item.kind === kind);
    return result === undefined || result.saved === null || result.refused !== null || result.problems.length > 0;
  });
}
