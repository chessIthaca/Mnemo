import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { TeamTransport } from "./teamEngine";
import {
  emptyProjectUsageView,
  type TeamDeleteOutcome,
  type TeamSnapshot,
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

function makeTeam() {
  let finishedKept = 5;
  const snapshot = (): TeamSnapshot => ({
    workers: [],
    slots: 2,
    active: 0,
    usage: emptyProjectUsageView(),
    finished_kept: finishedKept,
  });
  const transport: TeamTransport = {
    snapshot: vi.fn(async () => snapshot()),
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
    setSlots: vi.fn(async () => snapshot()),
    setFinishedKept: vi.fn(async (kept: number): Promise<TeamSnapshot> => {
      finishedKept = kept;
      return snapshot();
    }),
    deletePreview: vi.fn(async () => []),
    deleteWorkers: vi.fn(
      async (): Promise<TeamDeleteOutcome> => ({ results: [], snapshot: snapshot() }),
    ),
    messages: vi.fn(async () => []),
    onEvent: vi.fn(async () => () => {}),
  };
  return { transport };
}

function openProjectFinishedKept(): number | undefined {
  return get(app).projects.find((project) => project.id === "mnemo")?.finishedKept;
}

describe("finished sessions kept", () => {
  beforeEach(() => {
    harness.team = null;
    app.set(fixtureState());
  });

  it("saves the new cap through the transport and updates the project", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");

    actions.setFinishedKept(2);

    await vi.waitFor(() => expect(openProjectFinishedKept()).toBe(2));
    expect(team.transport.setFinishedKept).toHaveBeenCalledWith(2);
  });

  it("rejects an out-of-range finished sessions kept", async () => {
    const team = makeTeam();
    harness.team = team.transport;
    await actions.openProject("mnemo");

    actions.setFinishedKept(101);

    expect(get(app).toast?.message).toBe(
      "Finished sessions kept must be a whole number from 0 to 100.",
    );
    expect(team.transport.setFinishedKept).not.toHaveBeenCalled();
  });
});
