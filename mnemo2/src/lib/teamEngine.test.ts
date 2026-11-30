import { describe, expect, it, vi } from "vitest";
import {
  CHECK_ACTIVITY_CHANNEL,
  createTauriTeamTransport,
  DELETION_EVENT_CHANNEL,
  TEAM_CHANGED_CHANNEL,
  TEAM_EVENT_CHANNEL,
  type TeamTransport,
} from "./teamEngine";
import type { TeamFinding, TeamReviewEvidence } from "./teamState";

const FINDING: TeamFinding = {
  id: "F-1",
  severity: "low",
  title: "Example",
  detail: "Detail",
  file: "src/lib.rs",
  line: 1,
  status: "open",
  fix_commit: null,
  evidence: null,
  justification: null,
};

const EVIDENCE: TeamReviewEvidence = {
  unanchored_pass: true,
  intent: "intent",
  execution: "execution",
  integration: "integration",
  test_quality: "test quality",
  residual_risk: "residual risk",
  independent_reviewer_id: "audit-1",
  audit_adjudication: "accepted",
};

/** Every request/response method; the `listen` methods have their own tests. */
type CommandMethod = Exclude<
  keyof TeamTransport,
  "onEvent" | "onChanged" | "onDeletionEvent" | "onCheckActivity"
>;

interface CommandCase {
  args: unknown[];
  command: string;
  /** The exact IPC payload; absent when the command takes none. */
  payload?: Record<string, unknown>;
}

/**
 * One row per request/response method, keyed by the transport's own method
 * union: a newly added team command fails to compile until its row — and so
 * its IPC name and arguments — exists.
 */
const COMMANDS: Record<CommandMethod, CommandCase> = {
  snapshot: {
    args: [{ w1: 7 }],
    command: "team_snapshot",
    payload: { knownTranscripts: { w1: 7 } },
  },
  dispatch: {
    args: ["do it", "plan0001", 2, "test/scripted-a", "worker0001", "high"],
    command: "team_dispatch",
    payload: {
      brief: "do it",
      planId: "plan0001",
      step: 2,
      model: "test/scripted-a",
      reasoningEffort: "high",
      workerId: "worker0001",
    },
  },
  message: {
    args: ["w1", "status?"],
    command: "team_message",
    payload: { workerId: "w1", text: "status?" },
  },
  pause: { args: ["w1"], command: "team_pause", payload: { workerId: "w1" } },
  interrupt: { args: ["w1"], command: "team_interrupt", payload: { workerId: "w1" } },
  stop: { args: ["w1"], command: "team_stop", payload: { workerId: "w1" } },
  resume: { args: ["w1"], command: "team_resume", payload: { workerId: "w1" } },
  setModel: {
    args: ["w1", "test/scripted-b", null],
    command: "team_set_model",
    payload: { workerId: "w1", model: "test/scripted-b", reasoningEffort: null },
  },
  compact: { args: ["w1"], command: "team_compact", payload: { workerId: "w1" } },
  review: {
    args: ["w1", "summary", [FINDING], EVIDENCE],
    command: "team_review",
    payload: { workerId: "w1", summary: "summary", findings: [FINDING], evidence: EVIDENCE },
  },
  recordCheck: {
    args: ["w1", "workspace tests", "passed", "ok"],
    command: "team_record_check",
    payload: { workerId: "w1", name: "workspace tests", status: "passed", detail: "ok" },
  },
  resolveFinding: {
    args: ["w1", "F-1", "fixed", "verified", "checked by hand"],
    command: "team_resolve_finding",
    payload: {
      workerId: "w1",
      findingId: "F-1",
      status: "fixed",
      evidence: "verified",
      justification: "checked by hand",
    },
  },
  reviewFix: {
    args: ["w1", "F-1", "src/lib.rs", "old", "new"],
    command: "team_review_fix",
    payload: {
      workerId: "w1",
      findingId: "F-1",
      path: "src/lib.rs",
      oldString: "old",
      newString: "new",
    },
  },
  routeFix: {
    args: ["w1", "F-1"],
    command: "team_route_fix",
    payload: { workerId: "w1", findingId: "F-1" },
  },
  merge: { args: ["w1"], command: "team_merge", payload: { workerId: "w1" } },
  revertMerge: { args: ["w1"], command: "team_revert_merge", payload: { workerId: "w1" } },
  stopAll: { args: [], command: "team_stop_all" },
  setSlots: { args: [3], command: "team_set_slots", payload: { slots: 3 } },
  setFinishedKept: {
    args: [5],
    command: "team_set_finished_kept",
    payload: { finishedKept: 5 },
  },
  deletePreview: {
    args: [["w1", "w2"]],
    command: "team_delete_preview",
    payload: { workerIds: ["w1", "w2"] },
  },
  deleteWorkers: {
    args: [["w1"], true],
    command: "team_delete",
    payload: { workerIds: ["w1"], discardWork: true },
  },
  messages: { args: [], command: "team_messages" },
};

/** Bindings that record the calls the transport makes. */
function bindings() {
  const invoke = vi.fn(async () => ({ id: "w1" }));
  const listen = vi.fn(async () => () => {});
  return { invoke, listen };
}

function transportOf(b: ReturnType<typeof bindings>): TeamTransport {
  return createTauriTeamTransport({ invoke: b.invoke as never, listen: b.listen as never });
}

describe("teamEngine commands", () => {
  it.each(Object.entries(COMMANDS))(
    "%s sends its own native command and arguments",
    async (method: string, row: CommandCase) => {
      const b = bindings();
      const transport = transportOf(b);
      const call = transport[method as CommandMethod] as (
        ...args: unknown[]
      ) => Promise<unknown>;

      await call(...row.args);

      if (row.payload === undefined) {
        expect(b.invoke).toHaveBeenCalledWith(row.command);
      } else {
        expect(b.invoke).toHaveBeenCalledWith(row.command, row.payload);
      }
      expect(b.invoke).toHaveBeenCalledTimes(1);
    },
  );

  it("defaults every optional argument to null, never undefined", async () => {
    const b = bindings();
    const transport = transportOf(b);

    await transport.snapshot();
    await transport.dispatch("do it", "plan0001", 1);
    await transport.recordCheck("w1", "workspace tests", "failed");
    await transport.resolveFinding("w1", "F-1", "wontfix");

    expect(b.invoke).toHaveBeenNthCalledWith(1, "team_snapshot", { knownTranscripts: null });
    expect(b.invoke).toHaveBeenNthCalledWith(2, "team_dispatch", {
      brief: "do it",
      planId: "plan0001",
      step: 1,
      model: null,
      reasoningEffort: null,
      workerId: null,
    });
    expect(b.invoke).toHaveBeenNthCalledWith(3, "team_record_check", {
      workerId: "w1",
      name: "workspace tests",
      status: "failed",
      detail: null,
    });
    expect(b.invoke).toHaveBeenNthCalledWith(4, "team_resolve_finding", {
      workerId: "w1",
      findingId: "F-1",
      status: "wontfix",
      evidence: null,
      justification: null,
    });
  });
});

describe("teamEngine events", () => {
  it("subscribes to the team event channel", async () => {
    let seenChannel = "";
    const listen = vi.fn(async (channel: string, handler: (event: unknown) => void) => {
      seenChannel = channel;
      handler({ payload: { worker_id: "w1", generation: 1 } });
      return () => {};
    });
    const transport = createTauriTeamTransport({
      invoke: vi.fn(async () => ({})) as never,
      listen: listen as never,
    });
    const handler = vi.fn();
    await transport.onEvent(handler);
    expect(seenChannel).toBe(TEAM_EVENT_CHANNEL);
    expect(handler).toHaveBeenCalledWith({ worker_id: "w1", generation: 1 });
  });

  it("subscribes to the worker-deletion channel and forwards the progress", async () => {
    let seenChannel = "";
    const listen = vi.fn(async (channel: string, handler: (event: unknown) => void) => {
      seenChannel = channel;
      handler({
        payload: { phase: "deleting", worker_id: "w1", name: "ana", preview: null, error: null },
      });
      return () => {};
    });
    const transport = createTauriTeamTransport({
      invoke: vi.fn(async () => ({})) as never,
      listen: listen as never,
    });
    const handler = vi.fn();

    await transport.onDeletionEvent?.(handler);

    expect(seenChannel).toBe(DELETION_EVENT_CHANNEL);
    expect(handler).toHaveBeenCalledWith({
      phase: "deleting",
      worker_id: "w1",
      name: "ana",
      preview: null,
      error: null,
    });
  });

  it("subscribes to the check-activity channel and forwards the picture", async () => {
    let seenChannel = "";
    const activity = { running: null, queue: [], recent: [] };
    const listen = vi.fn(async (channel: string, handler: (event: unknown) => void) => {
      seenChannel = channel;
      handler({ payload: activity });
      return () => {};
    });
    const transport = createTauriTeamTransport({
      invoke: vi.fn(async () => ({})) as never,
      listen: listen as never,
    });
    const handler = vi.fn();

    await transport.onCheckActivity?.(handler);

    expect(seenChannel).toBe(CHECK_ACTIVITY_CHANNEL);
    expect(handler).toHaveBeenCalledWith(activity);
  });

  it("subscribes to the team-changed channel and signals each saved ledger", async () => {
    let seenChannel = "";
    const listen = vi.fn(async (channel: string, handler: (event: unknown) => void) => {
      seenChannel = channel;
      handler({ payload: null });
      return () => {};
    });
    const transport = createTauriTeamTransport({
      invoke: vi.fn(async () => ({})) as never,
      listen: listen as never,
    });
    const handler = vi.fn();

    await transport.onChanged?.(handler);

    expect(TEAM_CHANGED_CHANNEL).toBe("mnemo2://team-changed");
    expect(seenChannel).toBe(TEAM_CHANGED_CHANNEL);
    expect(handler).toHaveBeenCalledTimes(1);
  });
});
