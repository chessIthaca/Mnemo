import { describe, expect, it } from "vitest";
import type { Worker } from "./types";
import { workerBox } from "./workerComposer";

/** The box only reads these fields; the rest of the Worker is noise here. */
function box(overrides: Partial<Pick<Worker, "name" | "status" | "kind" | "reportDelivered" | "compacting">> = {}) {
  return workerBox({ name: "Kai", status: "idle", kind: "implementation", ...overrides });
}

type Overrides = Parameters<typeof box>[0];
type Want = { mode: string; canSend: boolean; placeholder?: string; sendLabel?: string; canPause?: boolean };

describe("workerBox", () => {
  const rows: Array<[string, Overrides, Want]> = [
    ["merged", { status: "merged" }, { mode: "done", canSend: false, placeholder: "Kai is done" }],
    ["merging", { status: "merging" }, { mode: "done", canSend: false, placeholder: "Kai is done" }],
    ["cancelled", { status: "cancelled" }, { mode: "done", canSend: false, placeholder: "Kai is done" }],
    ["completed implementation", { status: "completed" }, { mode: "done", canSend: false, placeholder: "Kai is done" }],
    ["in review", { status: "in_review" }, { mode: "done", canSend: false, placeholder: "Kai is done" }],
    ["audit that delivered its report", { kind: "audit", status: "working", reportDelivered: true }, { mode: "done", canSend: false, placeholder: "Kai finished its audit" }],
    ["completed audit", { kind: "audit", status: "completed" }, { mode: "done", canSend: false, placeholder: "Kai finished its audit" }],
    ["stopped", { status: "stopped" }, { mode: "blocked", canSend: false, placeholder: "Resume Kai to message it" }],
    ["interrupted", { status: "interrupted" }, { mode: "blocked", canSend: false, placeholder: "Resume Kai to message it" }],
    ["idle and compacting", { status: "idle", compacting: true }, { mode: "blocked", canSend: false, placeholder: "Kai is compacting" }],
    ["working", { status: "working" }, { mode: "steer", canSend: true, placeholder: "Steer Kai…", sendLabel: "Steer Kai", canPause: true }],
    ["dispatching", { status: "dispatching" }, { mode: "steer", canSend: true, canPause: true }],
    ["fixing", { status: "fixing" }, { mode: "steer", canSend: true, canPause: false }],
    ["idle", { status: "idle" }, { mode: "message", canSend: true, placeholder: "Message Kai", sendLabel: "Send message to Kai", canPause: false }],
    ["conflict", { status: "conflict" }, { mode: "message", canSend: true, canPause: false }],
    ["failed", { status: "failed" }, { mode: "message", canSend: true, canPause: false }],
    ["paused", { status: "paused" }, { mode: "message", canSend: true, canPause: false }],
  ];

  it.each(rows)("%s: mode, send, placeholder and pause", (_name, overrides, want) => {
    const result = box(overrides);
    expect(result.mode).toBe(want.mode);
    expect(result.canSend).toBe(want.canSend);
    if (want.placeholder !== undefined) expect(result.placeholder).toBe(want.placeholder);
    if (want.sendLabel !== undefined) expect(result.sendLabel).toBe(want.sendLabel);
    if (want.canPause !== undefined) expect(result.canPause).toBe(want.canPause);
  });
});
