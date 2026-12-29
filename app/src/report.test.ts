import { describe, expect, it } from "vitest";
import type { BackupReport, PersonalKind } from "./api";
import { hasSomethingLeft } from "./report";

const kinds: readonly PersonalKind[] = ["messages", "contacts", "calls", "calendar"];

function cleanReport(): BackupReport {
  return {
    finished: true,
    found: 0,
    copied: 0,
    copiedBytes: 0,
    alreadyHad: 0,
    kinds: [],
    leftOut: [],
    failed: [],
    refused: [],
    skipped: [],
    personal: kinds.map((kind) => ({ kind, saved: 0, attachments: 0, refused: null, problems: [] })),
    personalLeftOut: [],
    folder: "/invented/backup",
  };
}

describe("hasSomethingLeft", () => {
  it("is false for a clean report and true for each individual file list", () => {
    expect(hasSomethingLeft(cleanReport())).toBe(false);
    const base = cleanReport();
    const cases: BackupReport[] = [
      { ...base, failed: [{ path: "invented.jpg", reason: "Read error" }] },
      { ...base, refused: ["invented place"] },
      { ...base, skipped: ["invented place"] },
      { ...base, leftOut: [{ kind: "photos", files: 1, bytes: 2 }] },
    ];
    for (const report of cases) expect(hasSomethingLeft(report)).toBe(true);
  });

  it("is true when one personal list is absent", () => {
    const report = cleanReport();
    report.personal = report.personal.filter((item) => item.kind !== "calls");
    expect(hasSomethingLeft(report)).toBe(true);
  });

  it("is true when one result has saved null alone", () => {
    const report = cleanReport();
    report.personal = report.personal.map((item) => item.kind === "calls" ? { ...item, saved: null } : item);
    expect(hasSomethingLeft(report)).toBe(true);
  });

  it("is true when one result is refused despite a saved count", () => {
    const report = cleanReport();
    report.personal = report.personal.map((item) => item.kind === "calls" ? { ...item, refused: "invented refusal" } : item);
    expect(hasSomethingLeft(report)).toBe(true);
  });

  it("is true when one personal result has a problem", () => {
    const report = cleanReport();
    report.personal = report.personal.map((item) => item.kind === "calls" ? { ...item, problems: ["Invented problem"] } : item);
    expect(hasSomethingLeft(report)).toBe(true);
  });

  it("is true when a list is left out even if all four were saved", () => {
    expect(hasSomethingLeft({ ...cleanReport(), personalLeftOut: ["messages"] })).toBe(true);
  });
});
