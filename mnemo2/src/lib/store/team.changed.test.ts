import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TeamTransport } from "../teamEngine";
import {
  emptyProjectUsageView,
  type TeamDeleteOutcome,
  type TeamSnapshot,
  type TeamWorkerRecord,
} from "../teamState";

/**
 * A Claude Code agent worker changes its record without any team event, so the
 * host signals every saved ledger on `mnemo2://team-changed` and the window
 * resyncs its worker list on it (debounced by `scheduleTeamSync`).
 */
const harness = vi.hoisted(() => ({
  team: null as TeamTransport | null,
}));

vi.mock("../teamEngine", () => ({
  createTeamTransport: () => harness.team,
}));
vi.mock("../leadEngine", () => ({
  createLeadTransport: () => null,
}));
vi.mock("../projectEngine", () => ({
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
vi.mock("../runtime", () => ({
  isTauriRuntime: () => true,
  probeMnemo2Host: async () => true,
}));

import { actions, app } from "../store";
import { disconnectTeam } from "./team";
import { fixtureState } from "../../test/fixtures";

function workerRecord(id: string): TeamWorkerRecord {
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
    transcript: { messages: [] },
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

function snapshotOf(workers: TeamWorkerRecord[]): TeamSnapshot {
  return {
    workers,
    slots: 2,
    active: workers.length,
    usage: emptyProjectUsageView(),
    transcript_revs: {},
  };
}

function makeTeam() {
  let next = snapshotOf([workerRecord("w1")]);
  const snapshot = vi.fn(
    async (_known?: Record<string, number>): Promise<TeamSnapshot> => next,
  );
  let changed: (() => void) | null = null;
  const unlistenChanged = vi.fn();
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
    onChanged: vi.fn(async (handler: () => void) => {
      changed = handler;
      return unlistenChanged;
    }),
  };
  return {
    transport,
    snapshot,
    unlistenChanged,
    setNext(value: TeamSnapshot) {
      next = value;
    },
    /** The host saved the ledger: fire the handler the store registered. */
    fireChanged() {
      if (!changed) throw new Error("the store never subscribed to team-changed");
      changed();
    },
  };
}

describe("team-changed resync", () => {
  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
  });

  it("a team-changed event resyncs the worker list", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");
    expect(team.transport.onChanged).toHaveBeenCalledTimes(1);
    expect(get(app).workers.map((worker) => worker.id)).toEqual(["w1"]);

    // A Claude Code agent worker was dispatched: the host saved its record and
    // sent no team event, only the ledger-saved signal.
    team.setNext(snapshotOf([workerRecord("w1"), workerRecord("agent1")]));
    const calls = team.snapshot.mock.calls.length;
    team.fireChanged();

    await vi.waitFor(() =>
      expect(get(app).workers.map((worker) => worker.id)).toEqual(["w1", "agent1"]),
    );
    expect(team.snapshot).toHaveBeenCalledTimes(calls + 1);
  });

  it("coalesces a burst of team-changed signals into one resync", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");
    team.setNext(snapshotOf([workerRecord("w1"), workerRecord("agent1")]));
    const calls = team.snapshot.mock.calls.length;

    team.fireChanged();
    team.fireChanged();
    team.fireChanged();

    await vi.waitFor(() =>
      expect(get(app).workers.map((worker) => worker.id)).toEqual(["w1", "agent1"]),
    );
    expect(team.snapshot).toHaveBeenCalledTimes(calls + 1);
  });

  it("stops listening and ignores a late signal once the team disconnects", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");

    await disconnectTeam();
    expect(team.unlistenChanged).toHaveBeenCalledTimes(1);

    const calls = team.snapshot.mock.calls.length;
    team.fireChanged();
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(team.snapshot).toHaveBeenCalledTimes(calls);
  });
});
