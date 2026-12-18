import { render, screen, within } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { checkActivityFrom, type TeamCheckActivity } from "../lib/teamState";
import type { CheckActivity } from "../lib/types";
import ChecksView from "./ChecksView.svelte";

const NOW = Date.UTC(2026, 10, 28, 12, 0, 0);

/** A host-shaped activity: a merge train on its second command, two runs in line, two recent runs. */
function wireActivity(): TeamCheckActivity {
  return {
    running: {
      kind: "train",
      worker_ids: ["agentA", "agentB"],
      tip: null,
      train_sha: "abcdef0123456789",
      lead_tip: "1234567890abcdef",
      started_ms: NOW - 95_000,
      commands: ["cargo build", "cargo test --workspace", "npm test"],
      command_index: 1,
      command: "cargo test --workspace",
      command_started_ms: NOW - 65_000,
      output_tail: "running 12 tests\ntest alpha ... ok\n",
      finished: [{ command: "cargo build", status: "passed", duration_ms: 30_000, detail: null }],
    },
    queue: [
      { worker_id: "agentC", kind: "worker", queued_ms: NOW - 125_000 },
      { worker_id: null, kind: "lead", queued_ms: NOW - 5_000 },
    ],
    recent: [
      {
        kind: "worker",
        worker_ids: ["agentD"],
        tip: "feedface00000000",
        train_sha: null,
        lead_tip: null,
        started_ms: NOW - 600_000,
        finished_ms: NOW - 480_000,
        duration_ms: 120_000,
        result: "failed",
        commands: [
          { command: "cargo build", status: "passed", duration_ms: 40_000, detail: "exit 0, 40.0s" },
          { command: "cargo test --workspace", status: "failed", duration_ms: 80_000, detail: "exit 101, 80.0s" },
          { command: "npm test", status: "skipped", duration_ms: null, detail: "skipped: no changed file matches its paths" },
        ],
        note: null,
      },
      {
        kind: "lead",
        worker_ids: [],
        tip: null,
        train_sha: null,
        lead_tip: "0badc0de11111111",
        started_ms: NOW - 900_000,
        finished_ms: NOW - 890_000,
        duration_ms: 10_000,
        result: "passed",
        commands: [{ command: "cargo build", status: "flaky", duration_ms: 10_000, detail: "flaked: alpha" }],
        note: null,
      },
    ],
  };
}

function activity(): CheckActivity {
  const mapped = checkActivityFrom(wireActivity());
  if (!mapped) throw new Error("mapped activity");
  return mapped;
}

describe("ChecksView", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows the running train with its members, a live clock and the output tail", async () => {
    render(ChecksView, { activity: activity() });
    const now = screen.getByRole("region", { name: "Now" });
    expect(within(now).getByText("Merge train")).toBeTruthy();
    expect(within(now).getByText("agentA, agentB")).toBeTruthy();
    expect(within(now).getByText("train abcdef01")).toBeTruthy();
    expect(within(now).getByText("lead 12345678")).toBeTruthy();
    expect(within(now).getByLabelText("Elapsed time 1:35")).toBeTruthy();
    expect(within(now).getByLabelText("Elapsed time 1:05")).toBeTruthy();

    const rows = within(within(now).getByRole("list", { name: "Commands" })).getAllByRole("listitem");
    expect(rows.map((row) => row.getAttribute("data-state"))).toEqual(["done", "running", "pending"]);
    expect(rows[0].textContent).toContain("passed · 30.0 s");

    const tail = within(now).getByLabelText("Output tail");
    expect(tail.textContent).toBe("running 12 tests\ntest alpha ... ok\n");

    // The clock is live: it moves on its own.
    await vi.advanceTimersByTimeAsync(10_000);
    expect(within(now).getByLabelText("Elapsed time 1:45")).toBeTruthy();
  });

  it("shows_every_running_lane_command", () => {
    const wire = wireActivity();
    if (!wire.running) throw new Error("running");
    wire.running.command_index = 2;
    wire.running.command = "npm test";
    wire.running.command_started_ms = NOW - 20_000;
    wire.running.output_tail = "vitest run\n";
    wire.running.running_commands = [
      { index: 1, command: "cargo test --workspace", started_ms: NOW - 65_000, output_tail: "test alpha ... ok\n" },
      { index: 2, command: "npm test", started_ms: NOW - 20_000, output_tail: "vitest run\n" },
    ];
    const mapped = checkActivityFrom(wire);
    render(ChecksView, { activity: mapped });
    const now = screen.getByRole("region", { name: "Now" });

    const rows = within(within(now).getByRole("list", { name: "Commands" })).getAllByRole("listitem");
    expect(rows.map((row) => row.getAttribute("data-state"))).toEqual(["done", "running", "running"]);
    expect(within(rows[1]).getByLabelText("Elapsed time 1:05")).toBeTruthy();
    expect(within(rows[2]).getByLabelText("Elapsed time 0:20")).toBeTruthy();

    expect(within(now).getByLabelText("Output tail of cargo test --workspace").textContent).toBe("test alpha ... ok\n");
    expect(within(now).getByLabelText("Output tail of npm test").textContent).toBe("vitest run\n");
    expect(within(now).queryByLabelText("Output tail")).toBeNull();
    expect(within(now).getAllByRole("button", { name: /Pause scroll/ })).toHaveLength(1);
  });

  it("matches finished lane commands by name, not by finish order", () => {
    const wire = wireActivity();
    if (!wire.running) throw new Error("running");
    // npm test (index 2) ended first while cargo test (index 1) still runs.
    wire.running.finished = [
      { command: "cargo build", status: "passed", duration_ms: 30_000, detail: null },
      { command: "npm test", status: "failed", duration_ms: 9_000, detail: null },
    ];
    wire.running.running_commands = [
      { index: 1, command: "cargo test --workspace", started_ms: NOW - 65_000, output_tail: "" },
    ];
    render(ChecksView, { activity: checkActivityFrom(wire) });
    const now = screen.getByRole("region", { name: "Now" });
    const rows = within(within(now).getByRole("list", { name: "Commands" })).getAllByRole("listitem");
    expect(rows.map((row) => row.getAttribute("data-state"))).toEqual(["done", "running", "done"]);
    expect(rows[2].textContent).toContain("failed · 9.0 s");
    expect(within(now).getByLabelText("Output tail").textContent).toBe("Waiting for output…");
  });

  it("pauses and resumes following the output", async () => {
    render(ChecksView, { activity: activity() });
    const pause = screen.getByRole("button", { name: /Pause scroll/ });
    expect(pause.getAttribute("aria-pressed")).toBe("false");
    pause.click();
    await vi.advanceTimersByTimeAsync(0);
    const follow = screen.getByRole("button", { name: /Follow output/ });
    expect(follow.getAttribute("aria-pressed")).toBe("true");
  });

  it("lists the queue in order with wait times", () => {
    render(ChecksView, { activity: activity() });
    const queue = screen.getByRole("region", { name: "Queue" });
    const rows = within(queue).getAllByRole("listitem");
    expect(rows).toHaveLength(2);
    expect(rows[0].textContent).toContain("agentC");
    expect(within(rows[0]).getByLabelText("Elapsed time 2:05")).toBeTruthy();
    expect(rows[1].textContent).toContain("Lead checkout");
    expect(rows[1].textContent).toContain("lead");
    expect(within(rows[1]).getByLabelText("Elapsed time 0:05")).toBeTruthy();
  });

  it("shows recent runs with per-command rows and durations", () => {
    render(ChecksView, { activity: activity() });
    const recent = screen.getByRole("region", { name: "Recent" });
    const runs = recent.querySelectorAll("details.recent-run");
    expect(runs).toHaveLength(2);
    expect(runs[0].querySelector("summary")?.textContent).toContain("agentD");
    expect(runs[0].querySelector("summary")?.textContent).toContain("failed · 2m 00s");
    const commands = within(runs[0] as HTMLElement).getAllByRole("listitem");
    expect(commands.map((row) => row.getAttribute("data-status"))).toEqual(["passed", "failed", "skipped"]);
    expect(commands[1].textContent).toContain("failed · 1m 20s");
    expect(commands[1].textContent).toContain("exit 101");
    expect(commands[2].textContent).toContain("skipped: no changed file matches its paths");
    expect(runs[1].querySelector("summary")?.textContent).toContain("lead 0badc0de");
    expect(runs[1].textContent).toContain("flaked: alpha");
  });

  it("says when there is nothing to show", () => {
    render(ChecksView, { activity: null });
    expect(screen.getByRole("heading", { name: "No check runs yet" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Now" })).toBeNull();
  });

  it("shows an idle machine with history", () => {
    render(ChecksView, { activity: { ...activity(), running: null, queue: [] } });
    expect(screen.getByText("No check run on this machine right now.")).toBeTruthy();
    expect(screen.getByText("Nothing waits in line.")).toBeTruthy();
  });

  it("labels a running lead_run as a Lead run", () => {
    const wire = wireActivity();
    if (!wire.running) throw new Error("running");
    wire.running.kind = "command";
    wire.running.worker_ids = [];
    wire.running.tip = null;
    wire.running.train_sha = null;
    wire.running.lead_tip = "1234567890abcdef";
    wire.running.commands = ["cargo build --workspace"];
    wire.running.command_index = 0;
    wire.running.command = "cargo build --workspace";
    wire.running.finished = [];
    render(ChecksView, { activity: checkActivityFrom(wire) });
    const now = screen.getByRole("region", { name: "Now" });
    expect(within(now).getByText("Lead run")).toBeTruthy();
    expect(within(now).queryByText("Worker")).toBeNull();
  });
});
