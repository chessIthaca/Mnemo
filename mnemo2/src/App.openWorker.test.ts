import { render, screen } from "@testing-library/svelte";
import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import App from "./App.svelte";
import type { TeamTransport } from "./lib/teamEngine";
import {
  emptyProjectUsageView,
  type TeamSnapshot,
  type TeamWorkerRecord,
} from "./lib/teamState";
import type { OpenWorkerRequest } from "./lib/workerSelection";

/**
 * Claude Code pointing Mnemo2 at a worker: the helper's `show-worker` makes
 * the host raise the window and emit `mnemo2://open-worker`. The host is a
 * scripted fake; the app and its store are the real ones.
 */
const host = vi.hoisted(() => ({
  native: true,
  handlers: [] as ((request: OpenWorkerRequest) => void)[],
  unlisten: vi.fn(),
}));

/** The team runtime's snapshot the window reads; null keeps the team store unconnected. */
const team = vi.hoisted(() => ({ transport: null as TeamTransport | null }));

vi.mock("./lib/leadEngine", () => ({ createLeadTransport: () => null }));
vi.mock("./lib/teamEngine", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./lib/teamEngine")>()),
  createTeamTransport: () => team.transport,
}));
vi.mock("./lib/boardEngine", () => ({ createBoardTransport: () => null }));
vi.mock("./lib/projectEngine", () => ({ createProjectTransport: () => null }));
vi.mock("./lib/runtime", () => ({
  isTauriRuntime: () => true,
  probeMnemo2Host: async () => true,
}));
vi.mock("./lib/externalLeadEngine", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./lib/externalLeadEngine")>()),
  // Rendering the App starts the external-lead listeners too; keep them quiet.
  createExternalLeadTransport: () => null,
}));
vi.mock("./lib/workerSelection", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./lib/workerSelection")>()),
  createOpenWorkerTransport: () =>
    host.native
      ? {
          onOpenWorker: async (handler: (request: OpenWorkerRequest) => void) => {
            host.handlers.push(handler);
            return host.unlisten;
          },
        }
      : null,
}));

import { actions, app, createInitialState, selectedWorker } from "./lib/store";
import { connectTeam } from "./lib/store/team";
import { fixtureState } from "./test/fixtures";

const state = () => get(app);
// The lead view has its own status region ("Waiting on <worker>"), so the
// notice is told apart by its message, not its role.
const noticeOnScreen = () => screen.queryByText(/Claude Code asked to show a worker/);
const emitOpenWorker = (root: string, workerId: string) =>
  host.handlers.forEach((handler) => handler({ root, worker_id: workerId }));

/** One worker record as the host serializes it. */
function workerRecord(id: string, extra: Partial<TeamWorkerRecord> = {}): TeamWorkerRecord {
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
    ...extra,
  };
}

function snapshotOf(workers: TeamWorkerRecord[]): TeamSnapshot {
  return {
    workers,
    slots: 2,
    active: workers.length,
    usage: emptyProjectUsageView(),
  };
}

/** A team runtime whose snapshot the test swaps between syncs. */
function fakeTeam(initial: TeamWorkerRecord[]) {
  let next = snapshotOf(initial);
  const snapshot = vi.fn(async (_known?: Record<string, number>): Promise<TeamSnapshot> => next);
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
    deleteWorkers: vi.fn(async () => ({ results: [], snapshot: next })),
    messages: vi.fn(async () => []),
    onEvent: vi.fn(async () => () => {}),
  };
  return {
    transport,
    snapshot,
    setRecords(workers: TeamWorkerRecord[]) {
      next = snapshotOf(workers);
    },
  };
}

describe("Mnemo2 showing the worker Claude Code names", () => {
  beforeEach(async () => {
    team.transport = null;
    actions.resetDemo();
    host.native = true;
    host.handlers = [];
    host.unlisten.mockClear();
    app.set({ ...fixtureState(), route: "lead", selectedWorkerId: null });
    render(App);
    await actions.initOpenWorker();
  });

  it("opens mission control on the worker for the open project", async () => {
    emitOpenWorker("\\\\?\\C:\\AgenticCoder\\AgenticCoder\\", "kai");

    expect(await screen.findByRole("region", { name: "Mission Control" })).toBeTruthy();
    expect(state().route).toBe("team");
    expect(get(selectedWorker)?.id).toBe("kai");
    expect(noticeOnScreen()).toBeNull();
  });

  it("keeps the lead view and explains a request for another project", async () => {
    emitOpenWorker("C:/Games/Garden", "kai");

    const live = await screen.findByText(/Claude Code asked to show a worker in C:\/Games\/Garden/);
    expect(live.textContent).toContain("which is not open");
    expect(state().route).toBe("lead");
    expect(get(selectedWorker)).toBeNull();
    expect(screen.getByRole("textbox", { name: "Message the lead" })).toBeTruthy();
  });

  it("keeps the view and explains an unknown worker", async () => {
    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "nope");

    const live = await screen.findByText(/Claude Code asked to show worker nope/);
    expect(live.textContent).toContain("Mnemo");
    expect(state().route).toBe("lead");
    expect(get(selectedWorker)).toBeNull();
  });

  it("an open request for a worker the window has not loaded yet resyncs and selects it", async () => {
    // A Claude Code agent worker registers, works and hands back with no Mnemo
    // session, so no team event reaches the window and its list stays behind.
    const runtime = fakeTeam([workerRecord("ana")]);
    team.transport = runtime.transport;
    await connectTeam();
    expect(state().workers.map((worker) => worker.id)).toEqual(["ana"]);

    runtime.setRecords([
      workerRecord("ana"),
      workerRecord("menuSize01", { claude_agent: "sonnet", agent_phase: "running" }),
    ]);

    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "menuSize01");

    await vi.waitFor(() => expect(state().selectedWorkerId).toBe("menuSize01"));
    expect(state().route).toBe("team");
    expect(state().toast).toBeNull();
    expect(noticeOnScreen()).toBeNull();
  });

  it("still explains a worker the host does not know, after one resync", async () => {
    const runtime = fakeTeam([workerRecord("ana")]);
    team.transport = runtime.transport;
    await connectTeam();
    const reads = runtime.snapshot.mock.calls.length;

    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "nope");

    const live = await screen.findByText(/Claude Code asked to show worker nope/);
    expect(live.textContent).toContain("Mnemo");
    expect(runtime.snapshot).toHaveBeenCalledTimes(reads + 1);
    expect(state().route).toBe("lead");
    expect(state().selectedWorkerId).toBe("ana");
  });

  it("explains itself when no project is open", async () => {
    app.set(createInitialState());

    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "kai");

    const live = await screen.findByText(/no project is open/);
    expect(live.textContent).toContain("Claude Code asked to show a worker");
    expect(state().route).toBe("start");
    expect(get(selectedWorker)).toBeNull();
  });

  it("starts one listener, and only the live listener answers", async () => {
    await actions.initOpenWorker();
    expect(host.handlers).toHaveLength(1);

    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "sol");
    expect(state().selectedWorkerId).toBe("sol");
    expect(host.unlisten).not.toHaveBeenCalled();

    // A reset disconnects: the old handler's token is dead, so its events do nothing.
    actions.resetDemo();
    expect(host.unlisten).toHaveBeenCalledTimes(1);
    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "sol");
    expect(state().toast).toBeNull();

    await actions.initOpenWorker();
    expect(host.handlers).toHaveLength(2);
  });

  it("has nothing to listen to without the native shell", async () => {
    host.native = false;
    actions.resetDemo();
    const registered = host.handlers.length;

    await actions.initOpenWorker();
    expect(host.handlers).toHaveLength(registered);

    emitOpenWorker("C:/AgenticCoder/AgenticCoder", "kai");
    expect(state().toast).toBeNull();
    expect(state().projectId).toBeNull();
  });
});