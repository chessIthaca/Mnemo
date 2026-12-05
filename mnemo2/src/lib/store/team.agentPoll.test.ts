import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TeamTransport } from "../teamEngine";
import {
  emptyProjectUsageView,
  type TeamAgentView,
  type TeamDeleteOutcome,
  type TeamSnapshot,
  type TeamWorkerRecord,
} from "../teamState";
import type { LeadTranscriptMessage } from "../types";

/**
 * A Claude Code agent worker has no session pump, and its transcript growing
 * saves no ledger: nothing brings its new messages into Mission Control unless
 * the window asks for a snapshot itself. While such an agent runs, the window
 * polls the snapshot, so its chat follows the agent even when it is the only
 * worker running.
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

import { app } from "../store";
import { connectTeam, disconnectTeam } from "./team";
import { fixtureState } from "../../test/fixtures";

/** The assistant text the agent writes to its transcript while it works. */
const AGENT_TEXT = "the agent's first message, written to its transcript";

function workerRecord(
  id: string,
  messages: LeadTranscriptMessage[] = [],
): TeamWorkerRecord {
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
    transcript: { messages },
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
    claude_agent: "sonnet",
    agent_phase: "running",
  };
}

function assistant(text: string): LeadTranscriptMessage {
  return { role: "assistant", content: text };
}

function agentView(finished: boolean): TeamAgentView {
  return {
    id: "agent-1",
    transcript: "C:/repo/.agents/agent-1.jsonl",
    last_activity_ms: 1_787_400_000_000,
    tool_calls: 3,
    tokens: 120,
    finished,
    stalled: false,
  };
}

function snapshotOf(
  workers: TeamWorkerRecord[],
  agents?: Record<string, TeamAgentView>,
): TeamSnapshot {
  return {
    workers,
    slots: 2,
    active: workers.length,
    usage: emptyProjectUsageView(),
    transcript_revs: {},
    ...(agents ? { agents } : {}),
  };
}

function makeTeam(initial: TeamSnapshot) {
  let next = initial;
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
    onChanged: vi.fn(async () => () => {}),
  };
  return {
    transport,
    snapshot,
    setNext(value: TeamSnapshot) {
      next = value;
    },
  };
}

/** The bodies of the selected worker's thread entries, in order. */
function selectedBodies(): string[] {
  const state = get(app);
  const worker = state.workers.find((item) => item.id === state.selectedWorkerId);
  return (worker?.messages ?? []).map((entry) => ("body" in entry ? entry.body : ""));
}

describe("agent worker snapshot poll", () => {
  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
    vi.useFakeTimers();
  });

  afterEach(async () => {
    await disconnectTeam();
    vi.useRealTimers();
  });

  it("a running agent worker's chat refreshes without any team event", async () => {
    const team = makeTeam(snapshotOf([workerRecord("agent1")], { agent1: agentView(false) }));
    harness.team = team.transport;
    await connectTeam();
    expect(team.snapshot).toHaveBeenCalledTimes(1);
    expect(selectedBodies()).toEqual([]);

    // The agent wrote to its transcript; the ledger never changed and no team
    // event fired, so only the poll can bring the message in.
    team.setNext(
      snapshotOf([workerRecord("agent1", [assistant(AGENT_TEXT)])], { agent1: agentView(false) }),
    );
    await vi.advanceTimersByTimeAsync(3000);

    expect(team.snapshot).toHaveBeenCalledTimes(2);
    expect(selectedBodies()).toContain(AGENT_TEXT);
  });

  it("polling stops once no agent worker is running", async () => {
    const team = makeTeam(snapshotOf([workerRecord("agent1")], { agent1: agentView(false) }));
    harness.team = team.transport;
    await connectTeam();

    // The agent finished: the next snapshot says so, so no further poll starts.
    team.setNext(snapshotOf([workerRecord("agent1")], { agent1: agentView(true) }));
    await vi.advanceTimersByTimeAsync(3000);
    expect(team.snapshot).toHaveBeenCalledTimes(2);

    await vi.advanceTimersByTimeAsync(10_000);
    expect(team.snapshot).toHaveBeenCalledTimes(2);
  });

  it("disconnect stops the agent poll", async () => {
    const team = makeTeam(snapshotOf([workerRecord("agent1")], { agent1: agentView(false) }));
    harness.team = team.transport;
    await connectTeam();
    await disconnectTeam();

    // The project stays closed past the point the old poll would have fired,
    // then reopens: the closed project's timer must not fire into the new one.
    await vi.advanceTimersByTimeAsync(2500);
    await connectTeam();
    const calls = team.snapshot.mock.calls.length;
    await vi.advanceTimersByTimeAsync(500);
    expect(team.snapshot).toHaveBeenCalledTimes(calls);

    // The reopened project's own poll still runs.
    await vi.advanceTimersByTimeAsync(2500);
    expect(team.snapshot).toHaveBeenCalledTimes(calls + 1);
  });
});
