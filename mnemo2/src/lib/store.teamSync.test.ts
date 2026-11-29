import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TeamTransport } from "./teamEngine";
import {
  emptyProjectUsageView,
  type TeamDeleteOutcome,
  type TeamSnapshot,
  type TeamWorkerRecord,
} from "./teamState";

const harness = vi.hoisted(() => ({
  team: null as TeamTransport | null,
}));

vi.mock("./teamEngine", () => ({
  createTeamTransport: () => harness.team,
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

function workerRecord(id: string, texts: string[]): TeamWorkerRecord {
  return {
    id,
    name: `Worker ${id}`,
    brief: "do the task",
    model: "test/scripted-a",
    model_id: "scripted-a",
    branch: `wt/agent-${id}`,
    worktree: `C:/repo/.worktrees/agent-${id}`,
    status: "working",
    generation: 1,
    transcript: {
      messages: texts.map((content) => ({ role: "assistant", content })),
    },
    pending: null,
    used_tokens: 10,
    max_tokens: 100,
    total_tokens: 10,
    prompt_tokens: 8,
    completion_tokens: 2,
    cached_tokens: 3,
    requests: 2,
    cost_micros: 500_000,
    created_at_ms: 1_787_399_996_000,
    elapsed_ms: 4000,
    turns: 2,
    last_activity_ms: 1_787_400_000_000,
    checks: [],
    findings: [],
    review: null,
    fixer_finding_id: null,
    merge: null,
    error: null,
  };
}

function snapshotOf(workers: TeamWorkerRecord[], revs: Record<string, number>): TeamSnapshot {
  return {
    workers,
    slots: 2,
    active: workers.length,
    usage: emptyProjectUsageView(),
    transcript_revs: revs,
  };
}

function makeTeam() {
  let next = snapshotOf([workerRecord("w1", ["first message"])], { w1: 7 });
  const snapshot = vi.fn(
    async (_known?: Record<string, number>): Promise<TeamSnapshot> => next,
  );
  const transport: TeamTransport = {
    snapshot,
    dispatch: vi.fn(),
    message: vi.fn(),
    pause: vi.fn(),
    interrupt: vi.fn(),
    stop: vi.fn(),
    resume: vi.fn(),
    setModel: vi.fn(),
    compact: vi.fn(),
    review: vi.fn(),
    recordCheck: vi.fn(),
    resolveFinding: vi.fn(),
    reviewFix: vi.fn(),
    routeFix: vi.fn(),
    merge: vi.fn(),
    revertMerge: vi.fn(),
    stopAll: vi.fn(),
    setSlots: vi.fn(async (): Promise<TeamSnapshot> => next),
    setFinishedKept: vi.fn(),
    deletePreview: vi.fn(async () => []),
    deleteWorkers: vi.fn(
      async (): Promise<TeamDeleteOutcome> => ({ results: [], snapshot: next }),
    ),
    messages: vi.fn(async () => []),
    onEvent: vi.fn(async () => () => {}),
  };
  return {
    transport,
    snapshot,
    setNext(value: TeamSnapshot) {
      next = value;
    },
  };
}

describe("team sync transcript revisions", () => {
  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
  });

  it("sends back the revisions it holds and restores omitted transcripts", async () => {
    const team = makeTeam();
    harness.team = team.transport;

    // The first sync holds nothing, so it asks for every transcript and their
    // revisions; the startup path then syncs again with the revisions it got.
    await actions.openProject("mnemo");
    expect(team.snapshot).toHaveBeenNthCalledWith(1, {});
    expect(team.snapshot).toHaveBeenLastCalledWith({ w1: 7 });

    const thread = get(app).workers[0].messages;
    expect(thread).toHaveLength(1);
    expect(thread[0]).toMatchObject({ body: "first message" });

    // The host now leaves the transcript out: the cached one must come back
    // and the thread must not change.
    team.setNext({
      ...snapshotOf([workerRecord("w1", [])], { w1: 7 }),
      omitted_transcripts: ["w1"],
    });
    const calls = team.snapshot.mock.calls.length;
    await actions.syncTeam();

    expect(team.snapshot).toHaveBeenCalledTimes(calls + 1);
    expect(team.snapshot).toHaveBeenLastCalledWith({ w1: 7 });
    expect(get(app).workers[0].messages).toEqual(thread);
  });

  it("drops the cache and refetches everything when a revision no longer matches", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");

    // A left-out transcript the window cannot rebuild (a stale revision) makes
    // the store drop its cache and schedule a full resync instead of showing a
    // truncated thread.
    team.setNext({
      ...snapshotOf([workerRecord("w1", [])], { w1: 8 }),
      omitted_transcripts: ["w1"],
    });
    await actions.syncTeam();

    expect(get(app).workers[0].messages).toHaveLength(1);

    // The scheduled resync asks for every transcript again and heals the store.
    team.setNext(snapshotOf([workerRecord("w1", ["first message"])], { w1: 9 }));
    await vi.waitFor(() => expect(team.snapshot).toHaveBeenLastCalledWith({}));
    expect(get(app).workers[0].messages).toHaveLength(1);
    expect(get(app).workers[0].messages[0]).toMatchObject({ body: "first message" });
  });
});

describe("team sync worker hosts", () => {
  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
  });

  it("maps a record's remote checkout onto the worker's host, and leaves a local worker without one", async () => {
    const team = makeTeam();
    team.setNext(
      snapshotOf(
        [
          {
            ...workerRecord("w1", ["first message"]),
            remote: {
              node_id: "a".repeat(32),
              node_name: "studio",
              os: "macos",
              project: "0123456789ab",
              checkout: "mnemo-w1",
              path: "/Users/dev/Mnemo/checkouts/mnemo-w1",
              synced_tip: "abc1234",
              offline_since_ms: 1_787_400_050_000,
              ssh: "studio-ssh",
            },
          },
          workerRecord("w2", ["second message"]),
        ],
        { w1: 7, w2: 8 },
      ),
    );
    harness.team = team.transport;

    await actions.openProject("mnemo");

    const { workers } = get(app);
    // The name, OS, away mark and SSH link the row badge and the detail read.
    expect(workers[0].host).toEqual({
      name: "studio",
      os: "macos",
      offlineSinceMs: 1_787_400_050_000,
      ssh: "studio-ssh",
    });
    // A worker on this computer carries no host at all: no badge, no away line.
    expect(workers[1].host).toBeNull();
  });
});

describe("a review fix re-runs the checks and records the new tip", () => {
  /** A worker with one open finding and a passing check at `tip`. */
  function reviewedWorker(tip: string): TeamWorkerRecord {
    return {
      ...workerRecord("w1", ["first message"]),
      findings: [
        {
          id: "F-1",
          severity: "low",
          title: "weak assertion",
          detail: "the test cannot fail",
          file: "src/lib.rs",
          line: 12,
          status: "open",
          fix_commit: null,
          evidence: null,
          justification: null,
        },
      ],
      checks: [{ name: "workspace tests", status: "passed", detail: "ok", tip }],
    };
  }

  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
  });

  it("records the re-run check at the fixer's new tip from the refreshed snapshot", async () => {
    const team = makeTeam();
    const reviewed = reviewedWorker("tip-1");
    team.setNext(snapshotOf([reviewed], { w1: 7 }));
    harness.team = team.transport;
    await actions.openProject("mnemo");

    expect(get(app).workers[0].checks).toEqual([
      { name: "workspace tests", status: "passed", detail: "ok", tip: "tip-1" },
    ]);

    // The fix commit makes the host re-run the checks at the new tip.
    const fixed: TeamWorkerRecord = {
      ...reviewed,
      status: "in_review",
      checks: [
        { name: "workspace tests", status: "passed", detail: "ok", tip: "tip-1" },
        {
          name: "workspace tests",
          status: "passed",
          detail: "re-run at the fix tip",
          tip: "tip-2",
        },
      ],
      findings: [{ ...reviewed.findings[0], status: "fixed", fix_commit: "tip-2" }],
    };
    team.setNext(snapshotOf([fixed], { w1: 7 }));
    vi.mocked(team.transport.reviewFix).mockResolvedValue(fixed);
    const calls = team.snapshot.mock.calls.length;

    await actions.fixFinding("w1", "F-1", "the test cannot fail", "expect(value).toBe(true)");

    expect(team.transport.reviewFix).toHaveBeenCalledWith(
      "w1",
      "F-1",
      "src/lib.rs",
      "the test cannot fail",
      "expect(value).toBe(true)",
    );
    // performTeam re-reads the team: the row now shows the fixer's tip and the
    // check that was re-run at it, not the pre-fix record.
    expect(team.snapshot).toHaveBeenCalledTimes(calls + 1);
    const worker = get(app).workers[0];
    expect(worker.checks?.map((check) => check.tip)).toEqual(["tip-1", "tip-2"]);
    expect(worker.findings[0]).toMatchObject({ status: "fixed", fixCommit: "tip-2" });
  });
});
