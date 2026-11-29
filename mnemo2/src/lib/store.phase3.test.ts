import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TeamTransport } from "./teamEngine";
import {
  emptyProjectUsageView,
  findingFromWire,
  type TeamEvent,
  type TeamFinding,
  type TeamInboxEntry,
  type TeamMergeRecord,
  type TeamWorkerRecord,
  type WorkerDeletionPreview,
} from "./teamState";
import type { ReviewEvidence } from "./types";

const team = vi.hoisted(() => ({
  transport: null as TeamTransport | null,
}));

vi.mock("./teamEngine", () => ({
  createTeamTransport: () => team.transport,
}));
vi.mock("./leadEngine", () => ({
  createLeadTransport: () => null,
}));
vi.mock("./projectEngine", () => ({
  createProjectTransport: () => ({
    attach: async () => ({ conflict_pid: null, conflict_started_at: null }),
    preferences: async () => ({
      workbench_open: false,
      workbench_tab: "browser",
      workbench_width: 480,
      browser_url: "about:blank",
      diff_worker_id: null,
  board_width: null,
    }),
  }),
}));
vi.mock("./runtime", () => ({
  isTauriRuntime: () => true,
  probeMnemo2Host: async () => true,
}));

import { actions, app } from "./store";
import { fixtureState } from "../test/fixtures";

const finding: TeamFinding = {
  id: "F-1",
  severity: "low",
  title: "Rename the function",
  detail: "Use the behavior-specific name",
  file: "src/lib.rs",
  line: 1,
  status: "open",
  fix_commit: null,
  evidence: null,
  justification: null,
};

const merge: TeamMergeRecord = {
  commit: "merge-1",
  worker_tip: "tip-1",
  branch: "wt/agent-ana",
  target: "wt/lead",
  checks: ["workspace tests"],
  review_summary: "reviewed current tip",
  files: 1,
  additions: 4,
  deletions: 2,
  worker_model: "scripted-a",
  worker_tokens: 123,
  cost_micros: 500_000,
  merged_at_ms: 1_787_400_000_000,
  revert_commit: null,
};

function nativeWorker(overrides: Partial<TeamWorkerRecord> = {}): TeamWorkerRecord {
  return {
    id: "ana",
    name: "Ana",
    brief: "Implement the real task",
    model: "test/scripted-a",
    model_id: "scripted-a",
    branch: "wt/agent-ana",
    worktree: "C:/repo/.worktrees/agent-ana",
    status: "in_review",
    generation: 1,
    transcript: {
      messages: [
        { role: "user", content: "Implement the real task" },
        { role: "assistant", content: [{ type: "text", text: "Implemented" }] },
      ],
    },
    pending: null,
    used_tokens: 123,
    max_tokens: 1000,
    total_tokens: 123,
    prompt_tokens: 100,
    completion_tokens: 23,
    cached_tokens: 10,
    requests: 4,
    cost_micros: 500_000,
    created_at_ms: 1_787_399_935_000,
    elapsed_ms: 65_000,
    turns: 4,
    last_activity_ms: 1_787_400_000_000,
    checks: [{ name: "workspace tests", status: "passed", detail: "ok", tip: "tip-1" }],
    findings: [finding],
    review: { summary: "reviewed current tip", tip: "tip-1", reviewed_at_ms: 1_787_400_000_000 },
    fixer_finding_id: null,
    merge: null,
    error: null,
    ...overrides,
  };
}

function makeTransport(initial: TeamWorkerRecord) {
  let current = initial;
  let deleted = false;
  const transport: TeamTransport = {
    snapshot: vi.fn(async () => ({
      workers: deleted ? [] : [current],
      slots: 3,
      active: 1,
      usage: emptyProjectUsageView(),
    })),
    dispatch: vi.fn(async () => current),
    message: vi.fn(async () => current),
    pause: vi.fn(async () => current),
    interrupt: vi.fn(async () => current),
    stop: vi.fn(async () => current),
    resume: vi.fn(async () => current),
    setModel: vi.fn(async () => current),
    review: vi.fn(async () => current),
    recordCheck: vi.fn(async () => current),
    resolveFinding: vi.fn(async () => current),
    reviewFix: vi.fn(async () => current),
    routeFix: vi.fn(async () => current),
    merge: vi.fn(async () => {
      current = { ...current, status: "merged", merge };
      return current;
    }),
    revertMerge: vi.fn(async () => {
      current = {
        ...current,
        merge: { ...merge, revert_commit: "revert-1" },
      };
      return current;
    }),
    stopAll: vi.fn(async () => {}),
    setSlots: vi.fn(async () => ({ workers: [current], slots: 3, active: 1, usage: emptyProjectUsageView() })),
    setFinishedKept: vi.fn(),
    deletePreview: vi.fn(async (ids: string[]) => ids.map((id) => ({
      worker_id: id,
      name: current.name,
      branch: current.branch,
      live: false,
      checkout: true,
      pool: false,
      uncommitted: false,
      unmerged_commits: 2,
      shared_branch: false,
      blocked: null,
      superseded_by: null,
    }))),
    deleteWorkers: vi.fn(async (ids: string[]) => {
      deleted = true;
      return {
        results: ids.map((id) => ({ worker_id: id, name: current.name, error: null })),
        snapshot: { workers: [], slots: 3, active: 0, usage: emptyProjectUsageView() },
      };
    }),
    compact: vi.fn(async () => current),
    messages: vi.fn(async () => []),
    onEvent: vi.fn(async () => () => {}),
  };
  return transport;
}

async function openNativeTeam(transport: TeamTransport) {
  team.transport = transport;
  actions.openProject("mnemo");
  await vi.waitFor(() => expect(get(app).workers).toHaveLength(1));
}

describe("native Phase 3 store integration", () => {
  beforeEach(() => {
    team.transport = null;
    app.set(fixtureState());
  });

  afterEach(() => {
    actions.closeProject();
    team.transport = null;
  });

  it("maps durable workers, inline review/merge cards, revert, and stop-all", async () => {
    const transport = makeTransport(nativeWorker());
    await openNativeTeam(transport);

    const ana = get(app).workers[0];
    expect(ana).toMatchObject({
      tokens: 123,
      cost: 0.5,
      elapsed: "1m",
      turns: 4,
      review: { tip: "tip-1" },
    });
    expect(ana.findings[0].id).toBe("F-1");
    expect(ana.messages.map((message) => (message.kind === "tool" ? message.toolName : message.body))).toEqual([
      "Implement the real task",
      "Implemented",
    ]);
    expect(get(app).leadEntries.some(
      (entry) => entry.kind === "review" && entry.body === "reviewed current tip",
    )).toBe(true);

    await actions.mergeWorker("ana");
    expect(transport.merge).toHaveBeenCalledWith("ana");
    const mergeEntry = get(app).leadEntries.find((entry) => entry.kind === "merge");
    expect(mergeEntry).toMatchObject({
      kind: "merge",
      record: {
        commit: "merge-1",
        tokens: 123,
        cost: 0.5,
      },
    });

    await actions.revertMerge("ana");
    expect(transport.revertMerge).toHaveBeenCalledWith("ana");
    expect(get(app).workers[0].merge?.revertCommit).toBe("revert-1");
    expect(get(app).leadEntries.find((entry) => entry.kind === "merge")).toMatchObject({
      kind: "merge",
      record: { revertCommit: "revert-1" },
    });

    await actions.stopAll();
    expect(transport.stopAll).toHaveBeenCalled();
  });

  it("maps a worker's received-message inbox from the snapshot", async () => {
    const inbox: TeamInboxEntry[] = [
      { sender: "external_lead", kind: "prompt", text: "[From the lead (Claude Code)] Ship the ledger UI.", at_ms: 1_787_400_000_000 },
      { sender: "user", kind: "steer", text: "[From the user in mission control] Keep it collapsed by default.", at_ms: 1_787_400_060_000 },
    ];
    const transport = makeTransport(nativeWorker({ inbox }));
    await openNativeTeam(transport);

    expect(get(app).workers[0].inbox).toEqual([
      { sender: "external_lead", kind: "prompt", text: "[From the lead (Claude Code)] Ship the ledger UI.", atMs: 1_787_400_000_000 },
      { sender: "user", kind: "steer", text: "[From the user in mission control] Keep it collapsed by default.", atMs: 1_787_400_060_000 },
    ]);
  });

  it("keeps the inbox empty for a ledger saved before senders were recorded", async () => {
    const transport = makeTransport(nativeWorker());
    await openNativeTeam(transport);

    expect(get(app).workers[0].inbox).toEqual([]);
  });

  it("streams a working worker's Markdown and tools live, then shows the saved turn", async () => {
    const working = { ...nativeWorker(), status: "working" };
    const transport = makeTransport(working);
    let emit: (event: TeamEvent) => void = () => {};
    transport.onEvent = vi.fn(async (handler: (event: TeamEvent) => void) => {
      emit = handler;
      return () => {};
    });
    await openNativeTeam(transport);
    const saved = get(app).workers[0].messages.length;
    const send = (kind: string, extra: Record<string, unknown> = {}) =>
      emit({ worker_id: "ana", generation: 1, event: { agent: 4, event: { kind, ...extra } } });

    const fetches = vi.mocked(transport.snapshot).mock.calls.length;
    send("text_delta", { text: "## Progress\n\nParser **done**" });
    await new Promise((resolve) => setTimeout(resolve, 200));
    // Streaming text alone never refetches the whole team ledger.
    expect(transport.snapshot).toHaveBeenCalledTimes(fetches);
    send("tool_call_start", { index: 0, id: "live-call", name: "shell" });
    send("tool_result", { tool_call_id: "live-call", result: { success: true, output: "3 passing" } });
    const live = get(app).workers[0].messages;
    expect(live).toHaveLength(saved + 2);
    expect(live[saved]).toMatchObject({ from: "worker", body: "## Progress\n\nParser **done**" });
    expect(live[saved + 1]).toMatchObject({ kind: "tool", toolName: "shell", result: { success: true } });

    // The turn ends and its transcript is saved: the live tail gives way.
    transport.snapshot = vi.fn(async () => ({
      workers: [{
        ...working,
        status: "completed",
        transcript: {
          messages: [
            ...working.transcript.messages,
            { role: "assistant", content: "## Progress\n\nParser **done**" },
          ],
        },
      }],
      slots: 3,
      active: 1,
      usage: emptyProjectUsageView(),
    }));
    send("finished");
    await vi.waitFor(() => expect(get(app).workers[0].status).toBe("completed"));
    const final = get(app).workers[0].messages;
    expect(final.filter((entry) => entry.kind !== "tool" && entry.body === "## Progress\n\nParser **done**")).toHaveLength(1);
    expect(final.some((entry) => entry.kind === "tool" && entry.toolCallId === "live-call")).toBe(false);
  });

  it("previews a worker deletion, then deletes only on confirmation", async () => {
    const transport = makeTransport(nativeWorker());
    await openNativeTeam(transport);
    actions.selectWorker("ana");

    await actions.requestDeleteWorkers(["ana"]);
    expect(transport.deletePreview).toHaveBeenCalledWith(["ana"]);
    expect(get(app).workerDeletion?.rows[0].preview).toMatchObject({ worker_id: "ana", unmerged_commits: 2 });
    expect(transport.deleteWorkers).not.toHaveBeenCalled();

    await actions.confirmDeleteWorkers();
    // The preview showed unmerged commits, so the confirmed delete discards them.
    expect(transport.deleteWorkers).toHaveBeenCalledWith(["ana"], true);
    expect(get(app).workerDeletion).toBeNull();
    expect(get(app).workers).toHaveLength(0);
    expect(get(app).selectedWorkerId).toBeNull();
  });

  it("opens the deletion sheet at once and ignores a second request while one is open", async () => {
    const transport = makeTransport(nativeWorker());
    let resolvePreview: (previews: WorkerDeletionPreview[]) => void = () => {};
    const preview = new Promise<WorkerDeletionPreview[]>((resolve) => {
      resolvePreview = resolve;
    });
    transport.deletePreview = vi.fn(() => preview);
    await openNativeTeam(transport);

    // The sheet opens before the preview resolves, its rows checking.
    const opening = actions.requestDeleteWorkers(["ana"]);
    expect(get(app).workerDeletion).toMatchObject({
      phase: "checking",
      rows: [{ workerId: "ana", name: "Ana", preview: null, error: null, deleted: false }],
    });

    // A second request while one is open does nothing.
    await actions.requestDeleteWorkers(["ana"]);
    expect(transport.deletePreview).toHaveBeenCalledTimes(1);

    resolvePreview([
      {
        worker_id: "ana",
        name: "Ana",
        branch: "wt/agent-ana",
        live: false,
        checkout: true,
        pool: false,
        uncommitted: false,
        unmerged_commits: 0,
        shared_branch: false,
        blocked: null,
        superseded_by: null,
      },
    ]);
    await opening;
    expect(get(app).workerDeletion?.phase).toBe("ready");
    expect(get(app).workerDeletion?.rows[0].preview?.worker_id).toBe("ana");
    actions.cancelDeleteWorkers();
    expect(get(app).workerDeletion).toBeNull();
  });

  it("keeps the sheet open with a retry when a worker's deletion fails", async () => {
    const worker = nativeWorker();
    const transport = makeTransport(worker);
    let attempts = 0;
    transport.deleteWorkers = vi.fn(async (ids: string[]) => {
      attempts += 1;
      const failedAttempt = attempts === 1;
      return {
        results: ids.map((id) => ({
          worker_id: id,
          name: "Ana",
          error: failedAttempt ? "could not remove its checkout" : null,
        })),
        snapshot: {
          workers: failedAttempt ? [worker] : [],
          slots: 3,
          active: 0,
          usage: emptyProjectUsageView(),
        },
      };
    });
    // The team still lists the worker until a delete attempt succeeds.
    transport.snapshot = vi.fn(async () => ({
      workers: attempts < 2 ? [worker] : [],
      slots: 3,
      active: attempts < 2 ? 1 : 0,
      usage: emptyProjectUsageView(),
    }));
    await openNativeTeam(transport);
    await actions.requestDeleteWorkers(["ana"]);

    await actions.confirmDeleteWorkers();

    // The sheet stays open with the failed worker's error and its retry.
    const failed = get(app).workerDeletion;
    expect(failed?.phase).toBe("ready");
    expect(failed?.rows[0].error).toContain("could not remove");
    expect(failed?.rows[0].deleted).toBe(false);
    expect(get(app).workers).toHaveLength(1);

    // The retry deletes only the failed worker, then the sheet closes.
    await actions.confirmDeleteWorkers();
    expect(transport.deleteWorkers).toHaveBeenCalledTimes(2);
    expect(transport.deleteWorkers).toHaveBeenLastCalledWith(["ana"], true);
    expect(get(app).workerDeletion).toBeNull();
    expect(get(app).workers).toHaveLength(0);
  });

  it("keepUnmerged deletes only the workers without unmerged work", async () => {
    const losing = nativeWorker({ id: "ana", name: "Ana", status: "merged" });
    const clean = nativeWorker({ id: "bo", name: "Bo", branch: "wt/agent-bo", status: "merged" });
    let current = [losing, clean];
    const transport: TeamTransport = {
      ...makeTransport(clean),
      snapshot: vi.fn(async () => ({
        workers: current,
        slots: 3,
        active: 0,
        usage: emptyProjectUsageView(),
      })),
      deletePreview: vi.fn(async (ids: string[]) => ids.map((id) => ({
        worker_id: id,
        name: id === "ana" ? "Ana" : "Bo",
        branch: `wt/agent-${id}`,
        live: false,
        checkout: true,
        pool: false,
        uncommitted: false,
        unmerged_commits: id === "ana" ? 2 : 0,
        shared_branch: false,
        blocked: null,
        superseded_by: null,
      }))),
      deleteWorkers: vi.fn(async (ids: string[]) => {
        current = current.filter((worker) => !ids.includes(worker.id));
        return {
          results: ids.map((id) => ({ worker_id: id, name: id === "ana" ? "Ana" : "Bo", error: null })),
          snapshot: { workers: current, slots: 3, active: 0, usage: emptyProjectUsageView() },
        };
      }),
    };
    team.transport = transport;
    actions.openProject("mnemo");
    await vi.waitFor(() => expect(get(app).workers).toHaveLength(2));

    await actions.requestDeleteOldWorkers();
    await actions.confirmDeleteWorkers({ keepUnmerged: true });

    // The clean worker goes; the one whose delete would lose its commits stays.
    expect(transport.deleteWorkers).toHaveBeenCalledWith(["bo"], false);
    expect(get(app).workers.map((worker) => worker.id)).toEqual(["ana"]);
    expect(get(app).toast?.message).toBe(
      "Deleted 1 worker and its history; kept 1 with unmerged work.",
    );
  });

  it("offers only finished workers for bulk deletion", async () => {
    const active = makeTransport(nativeWorker());
    await openNativeTeam(active);
    await actions.requestDeleteOldWorkers();
    expect(active.deletePreview).not.toHaveBeenCalled();
    expect(get(app).workerDeletion).toBeNull();
    actions.closeProject();

    app.set(fixtureState());
    const stopped = makeTransport({ ...nativeWorker(), status: "stopped" });
    await openNativeTeam(stopped);
    await actions.requestDeleteOldWorkers();
    expect(stopped.deletePreview).toHaveBeenCalledWith(["ana"]);
    actions.cancelDeleteWorkers();
    expect(get(app).workerDeletion).toBeNull();
    expect(stopped.deleteWorkers).not.toHaveBeenCalled();
  });

  it("delete old workers offers finished audit workers", async () => {
    const merged = nativeWorker({ id: "mia", name: "Mia", status: "merged" });
    const audit = nativeWorker({
      id: "rex",
      name: "Rex",
      status: "completed",
      kind: "audit",
      audit_target: "mia",
      audit_tip: "tip-1",
    });
    const implementation = nativeWorker({ id: "ivo", name: "Ivo", status: "completed" });
    // A host older than `superseded_by` sends previews without the field.
    const transport: TeamTransport = {
      ...makeTransport(merged),
      snapshot: vi.fn(async () => ({
        workers: [merged, audit, implementation],
        slots: 3,
        active: 0,
        usage: emptyProjectUsageView(),
      })),
      deletePreview: vi.fn(async (ids: string[]) => ids.map((id) => ({
        worker_id: id,
        name: "Rex",
        branch: "wt/agent-rex",
        live: false,
        checkout: true,
        pool: false,
        uncommitted: false,
        unmerged_commits: 1,
        shared_branch: false,
        blocked: null,
      }) as WorkerDeletionPreview)),
    };
    team.transport = transport;
    actions.openProject("mnemo");
    await vi.waitFor(() => expect(get(app).workers).toHaveLength(3));

    await actions.requestDeleteOldWorkers();
    // Offered: the merged worker and the finished audit; the completed
    // implementation worker still awaits review and is never offered.
    expect(transport.deletePreview).toHaveBeenCalledWith(["mia", "rex"]);
    // An older host's previews read superseded_by as null, never undefined.
    expect(
      get(app).workerDeletion?.rows.every((row) => row.preview?.superseded_by === null),
    ).toBe(true);
  });

  it("routes every finding and check operation through the real transport", async () => {
    const transport = makeTransport(nativeWorker());
    await openNativeTeam(transport);

    const evidence: ReviewEvidence = {
      unanchoredPass: true,
      intent: "record the intent-driven review",
      execution: "the action serializes evidence for team_review",
      integration: "the merge gate reads the same record",
      testQuality: "the transport payload is asserted below",
      residualRisk: "host validation remains authoritative",
    };
    await actions.reviewWorker("ana", "delta review", [findingFromWire(finding)], evidence);
    await actions.recordWorkerCheck("ana", "workspace tests", "passed", "ok");
    await actions.fixFinding("ana", "F-1", "old", "new");
    await actions.spawnFixer("ana", "F-1");
    await actions.resolveFinding("ana", "F-1", "fixed", "verified");
    await actions.wontfixFinding("ana", "F-1", "justified separately");
    await actions.compactWorker("ana");

    expect(transport.compact).toHaveBeenCalledWith("ana");
    expect(transport.review).toHaveBeenCalledWith("ana", "delta review", [finding], {
      unanchored_pass: true,
      intent: "record the intent-driven review",
      execution: "the action serializes evidence for team_review",
      integration: "the merge gate reads the same record",
      test_quality: "the transport payload is asserted below",
      residual_risk: "host validation remains authoritative",
    });
    expect(transport.recordCheck).toHaveBeenCalledWith(
      "ana",
      "workspace tests",
      "passed",
      "ok",
    );
    expect(transport.reviewFix).toHaveBeenCalledWith(
      "ana",
      "F-1",
      "src/lib.rs",
      "old",
      "new",
    );
    expect(transport.routeFix).toHaveBeenCalledWith("ana", "F-1");
    expect(transport.resolveFinding).toHaveBeenNthCalledWith(
      1,
      "ana",
      "F-1",
      "fixed",
      "verified",
      null,
    );
    expect(transport.resolveFinding).toHaveBeenNthCalledWith(
      2,
      "ana",
      "F-1",
      "wontfix",
      null,
      "justified separately",
    );
  });

  it("maps a legacy worker record to an implementation worker with no evidence", async () => {
    const transport = makeTransport(nativeWorker());
    await openNativeTeam(transport);

    expect(get(app).workers[0]).toMatchObject({
      kind: "implementation",
      reviewRisk: "standard",
      auditTarget: undefined,
      auditTip: undefined,
    });
    expect(get(app).workers[0].review?.tip).toBe("tip-1");
    expect(get(app).workers[0].review?.evidence).toBeUndefined();
  });

  it("maps a high-risk audit worker and its review evidence into the UI", async () => {
    const transport = makeTransport(nativeWorker({
      id: "audit-1",
      name: "Ada",
      kind: "audit",
      review_risk: "high",
      audit_target: "ana",
      audit_tip: "tip-1",
      review: {
        summary: "audited tip-1",
        tip: "tip-1",
        reviewed_at_ms: 1_787_400_000_000,
        evidence: {
          unanchored_pass: true,
          intent: "intent",
          execution: "execution",
          integration: "integration",
          test_quality: "test quality",
          residual_risk: "residual risk",
          independent_reviewer_id: "audit-1",
          audit_adjudication: "accepted",
        },
      },
    }));
    await openNativeTeam(transport);

    expect(get(app).workers[0]).toMatchObject({
      kind: "audit",
      reviewRisk: "high",
      auditTarget: "ana",
      auditTip: "tip-1",
      review: {
        tip: "tip-1",
        evidence: {
          unanchoredPass: true,
          intent: "intent",
          execution: "execution",
          integration: "integration",
          testQuality: "test quality",
          residualRisk: "residual risk",
          independentReviewerId: "audit-1",
          auditAdjudication: "accepted",
        },
      },
    });
  });

  it("switches a working worker live, noting the switch until the new model serves", async () => {
    const initial = nativeWorker({ status: "working", model: "test/scripted-a" });
    const transport = makeTransport(initial);
    const handlers: ((event: TeamEvent) => void)[] = [];
    let record = initial;
    transport.setModel = vi.fn(async (_workerId: string, model: string) => {
      // The live-switch contract: the record keeps running and its model_id
      // is cleared; the next request serves on the new model.
      record = { ...record, model, model_id: null };
      return record;
    });
    transport.snapshot = vi.fn(async () => ({
      workers: [record],
      slots: 3,
      active: 1,
      usage: emptyProjectUsageView(),
    }));
    transport.onEvent = vi.fn(async (handler: (event: TeamEvent) => void) => {
      handlers.push(handler);
      return () => {};
    });
    await openNativeTeam(transport);

    await actions.setWorkerModel("ana", "test/deep", null);

    expect(transport.setModel).toHaveBeenCalledWith("ana", "test/deep", null);
    const state = get(app);
    // No stop or resume: the worker kept working, now on the new model.
    expect(state.workers[0].status).toBe("working");
    expect(state.workers[0].model).toBe("test/deep");
    expect(state.toast?.message).toBe("Ana keeps working; it runs on test/deep from its next call.");
    expect(state.workers[0].messages.at(-1)).toMatchObject({
      kind: "model_switch",
      model: "test/deep",
      applied: false,
      body: "Model changed to deep by you; it takes effect on the next call",
    });

    // The kernel's ModelChanged arrives once the new model serves: the note
    // flips to its confirmed text, without a second copy.
    const modelChanged: TeamEvent = {
      worker_id: "ana",
      generation: 1,
      event: { agent: 7, event: { kind: "model_changed", model: "deep", provider: "test", reasoning_effort: null } },
    };
    for (const handler of handlers) handler(modelChanged);
    await vi.waitFor(() => {
      expect(get(app).workers[0].messages.at(-1)).toMatchObject({
        kind: "model_switch",
        applied: true,
        body: "Now running on deep",
      });
    });
    expect(
      get(app).workers[0].messages.filter((entry) => entry.kind === "model_switch"),
    ).toHaveLength(1);
  });

  it("keeps the non-running path unchanged: idle toast, no thread note", async () => {
    const transport = makeTransport(nativeWorker());
    let record = nativeWorker();
    transport.setModel = vi.fn(async (_workerId: string, model: string) => {
      record = { ...record, model, model_id: null };
      return record;
    });
    transport.snapshot = vi.fn(async () => ({
      workers: [record],
      slots: 3,
      active: 1,
      usage: emptyProjectUsageView(),
    }));
    await openNativeTeam(transport);

    await actions.setWorkerModel("ana", "test/deep", null);

    const state = get(app);
    expect(state.toast?.message).toBe("Ana now runs on test/deep. Message it to continue.");
    expect(state.workers[0].messages.some((entry) => entry.kind === "model_switch")).toBe(false);
  });
});
