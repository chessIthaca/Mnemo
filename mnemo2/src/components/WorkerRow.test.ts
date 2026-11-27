import { cleanup, fireEvent, render, screen } from "@testing-library/svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { app } from "../lib/store";
import type { Worker } from "../lib/types";
import { createWorkers, fixtureState } from "../test/fixtures";
import { defineTokenSentinels, tokenSentinels } from "../test/tokens";
import ActivityStatus from "./ActivityStatus.svelte";
import WorkerRow from "./WorkerRow.svelte";

const brief = [
  "# Plan: Mission control summaries",
  "",
  "- clamp the row with `-webkit-line-clamp`",
  "- keep the **full brief** in the worker detail",
].join("\n");

const worker = (): Worker => ({ ...createWorkers()[0], task: brief });

describe("WorkerRow", () => {
  let clearTokens: () => void;

  beforeEach(() => {
    app.set(fixtureState());
    clearTokens = defineTokenSentinels();
  });

  afterEach(() => clearTokens());

  it("renders the summary, not the raw Markdown, in the three-line clamp", () => {
    const { container } = render(WorkerRow, { worker: worker(), onSelect: vi.fn() });
    // The clamp lives on .worker-task; it must hold the plain summary.
    const task = container.querySelector<HTMLElement>(".worker-task");
    expect(task?.textContent).toBe(
      "Plan: Mission control summaries clamp the row with -webkit-line-clamp keep the full brief in the worker detail",
    );
    expect(task?.getAttribute("title")).toBe(task?.textContent);
    expect(container.textContent).not.toContain("**");
    expect(container.textContent).not.toContain("`");
  });

  it("clamps the task text to three lines above a visible progress track", () => {
    render(WorkerRow, { worker: worker(), onSelect: vi.fn() });

    const summary = document.querySelector<HTMLElement>(".worker-task");
    const progress = document.querySelector<HTMLElement>(".worker-progress");
    const bar = progress?.querySelector<HTMLElement>("span");
    if (!summary || !progress || !bar) throw new Error("Worker summary or progress bar missing");

    expect(getComputedStyle(summary).webkitLineClamp).toBe("3");
    // The track is a real box that clips its bar, and the bar fills it.
    const progressStyle = getComputedStyle(progress);
    expect(progressStyle.display).toBe("block");
    expect(progressStyle.overflow).toBe("hidden");
    expect(getComputedStyle(bar).display).toBe("block");
    expect(getComputedStyle(bar).height).toBe("100%");
  });

  it("still opens the worker when the row is clicked", async () => {
    const onSelect = vi.fn();
    render(WorkerRow, { worker: worker(), onSelect });
    await fireEvent.click(screen.getByRole("button", { name: "Open Ana worker thread" }));
    expect(onSelect).toHaveBeenCalledWith("ana");
  });

  it("shows the live phase and a ticking timer while the worker runs", () => {
    const running = {
      ...worker(),
      status: "working",
      createdAtMs: Date.now() - 18 * 60_000,
      activity: {
        phase: "tool",
        toolName: "shell",
        toolArgs: null,
        turnStartedAtMs: Date.now() - 72_000,
        phaseSinceMs: Date.now() - 5_000,
      },
    } as Worker;
    const { container } = render(WorkerRow, { worker: running, onSelect: vi.fn() });

    const live = container.querySelector<HTMLElement>(".worker-live .thinking-status");
    expect(live?.textContent).toContain("Running shell…");
    // The timer ticks since the worker was created, not the static elapsed text.
    expect(live?.textContent).toContain("18:");
    expect(live?.classList.contains("meta")).toBe(true);
    expect(getComputedStyle(live!).fontSize).toBe(tokenSentinels["--text-meta"]);
    // The static cost-and-elapsed line is gone while the worker runs.
    expect(container.querySelector(".worker-meta small")).toBeNull();
  });

  it("keeps the dot solid when the worker waits on the human", () => {
    const waiting = {
      ...worker(),
      status: "needs_you",
      needsYou: true,
      createdAtMs: Date.now() - 5 * 60_000,
      activity: {
        phase: "waiting",
        toolName: null,
        toolArgs: null,
        turnStartedAtMs: Date.now() - 30_000,
        phaseSinceMs: Date.now() - 1_000,
      },
    } as Worker;
    const { container } = render(WorkerRow, { worker: waiting, onSelect: vi.fn() });

    const live = container.querySelector<HTMLElement>(".worker-live .thinking-status");
    expect(live?.textContent).toContain("Waiting on you");
    expect(live?.classList.contains("still")).toBe(true);
  });

  it("keeps the finished worker's static cost and elapsed line", () => {
    const { container } = render(WorkerRow, { worker: worker(), onSelect: vi.fn() });

    const line = container.querySelector<HTMLElement>(".worker-meta small");
    expect(line?.textContent).toContain("$1.84 · 26m");
    expect(container.querySelector(".worker-live")).toBeNull();
  });

  it("puts every row's status in one fixed column that truncates its text", () => {
    const columnBasis = (w: Worker): string => {
      const { container, unmount } = render(WorkerRow, { worker: w, onSelect: vi.fn() });
      const meta = container.querySelector<HTMLElement>(".worker-meta");
      if (!meta) throw new Error("status column missing");
      const basis = getComputedStyle(meta).flexBasis;
      unmount();
      return basis;
    };
    const running = {
      ...worker(),
      status: "working",
      createdAtMs: Date.now() - 18 * 60_000,
      activity: {
        phase: "tool",
        toolName: "shell",
        toolArgs: null,
        turnStartedAtMs: Date.now() - 72_000,
        phaseSinceMs: Date.now() - 5_000,
      },
    } as Worker;

    // The column neither grows nor shrinks with its text, and every row shares one
    // basis, so the pill and the line under it start at the same x on every row.
    const finishedBasis = columnBasis(worker());
    expect(columnBasis(running)).toBe(finishedBasis);
    expect(columnBasis({ ...worker(), status: "failed" })).toBe(finishedBasis);
    expect(finishedBasis).not.toBe("auto");

    const { container } = render(WorkerRow, { worker: worker(), onSelect: vi.fn() });
    const meta = container.querySelector<HTMLElement>(".worker-meta");
    if (!meta) throw new Error("status column missing");
    const column = getComputedStyle(meta);
    expect(column.flexGrow).toBe("0");
    expect(column.flexShrink).toBe("0");
    expect(column.minWidth).toBe("0px");

    // The finished row's cost-and-elapsed line fills the column and truncates.
    const line = meta.querySelector<HTMLElement>("small");
    if (!line) throw new Error("cost and elapsed line missing");
    const lineStyle = getComputedStyle(line);
    expect(lineStyle.minWidth).toBe("0px");
    expect(lineStyle.overflow).toBe("hidden");
    expect(lineStyle.textOverflow).toBe("ellipsis");
    expect(lineStyle.whiteSpace).toBe("nowrap");
  });

  it("truncates a long agent-phase pill and a long live label, never the timer", () => {
    const agent = render(WorkerRow, {
      worker: { ...worker(), status: "working", agentPhase: "stalled" } as Worker,
      onSelect: vi.fn(),
    });
    const pill = agent.container.querySelector<HTMLElement>(".status-label");
    if (!pill) throw new Error("status pill missing");
    expect(getComputedStyle(pill).overflow).toBe("hidden");
    expect(getComputedStyle(pill).textOverflow).toBe("ellipsis");
    agent.unmount();

    const running = {
      ...worker(),
      status: "working",
      createdAtMs: Date.now() - 18 * 60_000,
      activity: {
        phase: "tool",
        toolName: "shell",
        toolArgs: null,
        turnStartedAtMs: Date.now() - 72_000,
        phaseSinceMs: Date.now() - 5_000,
      },
    } as Worker;
    const { container } = render(WorkerRow, { worker: running, onSelect: vi.fn() });

    const live = container.querySelector<HTMLElement>(".worker-live .thinking-status");
    if (!live) throw new Error("live status row missing");
    // The row opts the shared status row into truncation; the lead chat and thread do not.
    expect(live.classList.contains("truncate")).toBe(true);
    expect(getComputedStyle(live).minWidth).toBe("0px");

    const label = live.querySelector<HTMLElement>(".thinking-label");
    if (!label) throw new Error("live label missing");
    const labelStyle = getComputedStyle(label);
    expect(labelStyle.overflow).toBe("hidden");
    expect(labelStyle.textOverflow).toBe("ellipsis");
    expect(labelStyle.whiteSpace).toBe("nowrap");

    // The timer is the part that must stay whole.
    const timer = live.querySelector<HTMLElement>(".elapsed-time");
    if (!timer) throw new Error("live timer missing");
    expect(getComputedStyle(timer).flexShrink).toBe("0");
    expect(getComputedStyle(timer).whiteSpace).toBe("nowrap");

    // Opt-in only: the shared status row elsewhere keeps its natural width.
    cleanup();
    const shared = render(ActivityStatus, { label: "Thinking…", startedAtMs: Date.now() - 5_000 });
    const status = shared.container.querySelector<HTMLElement>(".thinking-status");
    if (!status) throw new Error("shared status row missing");
    expect(status.classList.contains("truncate")).toBe(false);
    const sharedLabel = status.querySelector<HTMLElement>(".thinking-label");
    if (!sharedLabel) throw new Error("shared status label missing");
    expect(getComputedStyle(sharedLabel).textOverflow).not.toBe("ellipsis");
  });

  it("shows the dispatch routing chip and the live nudge chip", () => {
    const routed: Worker = {
      ...worker(),
      tier: "routine",
      routing: {
        laya_tier: "routine",
        confidence: 0.62,
        cleared: true,
        lead_tier: null,
        routed_by: "laya",
        ran_tier: "routine",
        nudged: "high",
      },
    };
    const { container } = render(WorkerRow, { worker: routed, onSelect: vi.fn() });
    expect(screen.getByText("Laya: routine 0.62")).toBeTruthy();
    expect(screen.getByText("Laya suggests high — stuck")).toBeTruthy();
    expect(container.querySelectorAll(".route-chip")).toHaveLength(2);
    // The chips sit on their own line under the name; the name line keeps the model.
    expect(container.querySelector(".worker-name .route-chip")).toBeNull();
    expect(container.querySelector(".worker-route .route-chip")).not.toBeNull();
    expect(container.querySelector(".worker-name .model-badge")?.textContent).toContain("kimi-k3.1-pro");
  });

  it("clears the nudge chip once the worker finished, keeping the routing chip", () => {
    const routed: Worker = {
      ...worker(),
      status: "merged",
      tier: "routine",
      routing: {
        laya_tier: "routine",
        confidence: 0.62,
        cleared: true,
        lead_tier: null,
        routed_by: "laya",
        ran_tier: "routine",
        nudged: "high",
      },
    };
    const { container } = render(WorkerRow, { worker: routed, onSelect: vi.fn() });
    expect(screen.queryByText(/Laya suggests/)).toBeNull();
    expect(screen.getByText("Laya: routine 0.62")).toBeTruthy();
    expect(container.querySelectorAll(".route-chip")).toHaveLength(1);
    // The routing chip moved off the name line; the model stayed on it.
    expect(container.querySelector(".worker-name .route-chip")).toBeNull();
    expect(container.querySelector(".worker-route .route-chip")).not.toBeNull();
    expect(container.querySelector(".worker-name .model-badge")?.textContent).toContain("kimi-k3.1-pro");
  });

  it("renders no route line when the dispatch recorded no routing", () => {
    const unrouted: Worker = { ...worker(), routing: null };
    const { container } = render(WorkerRow, { worker: unrouted, onSelect: vi.fn() });

    // No decision and no nudge: there is no route line at all…
    expect(container.querySelector(".worker-route")).toBeNull();
    // …and the model still sits on the name line.
    expect(container.querySelector(".worker-name .model-badge")?.textContent).toContain("kimi-k3.1-pro");
  });

  it("shows a worker waiting for its Claude Code agent in place of the working status", () => {
    const waiting: Worker = { ...worker(), status: "working", agentPhase: "awaiting_launch" };
    const { container } = render(WorkerRow, { worker: waiting, onSelect: vi.fn() });
    const label = container.querySelector<HTMLElement>(".status-label");
    expect(label?.textContent).toBe("Waiting for Claude Code agent");
    expect(label?.getAttribute("data-agent-phase")).toBe("awaiting_launch");
    expect(label?.title).toBe("Waiting for Claude Code agent");
  });

  it("shows a worker whose Claude Code agent is running in place of the working status", () => {
    const running: Worker = { ...worker(), status: "working", agentPhase: "running" };
    const { container } = render(WorkerRow, { worker: running, onSelect: vi.fn() });
    const label = container.querySelector<HTMLElement>(".status-label");
    expect(label?.textContent).toBe("Claude Code agent running");
    expect(label?.getAttribute("data-agent-phase")).toBe("running");
  });

  it("shows a stalled Claude Code agent in place of the working status", () => {
    const stalled: Worker = { ...worker(), status: "working", agentPhase: "stalled" };
    const { container } = render(WorkerRow, { worker: stalled, onSelect: vi.fn() });
    const label = container.querySelector<HTMLElement>(".status-label");
    expect(label?.textContent).toBe("Claude Code agent silent for 10+ min");
    expect(label?.getAttribute("data-agent-phase")).toBe("stalled");
  });

  it("keeps the plain status text once the agent finished", () => {
    const finished: Worker = { ...worker(), status: "working", agentPhase: "finished" };
    const { container } = render(WorkerRow, { worker: finished, onSelect: vi.fn() });
    const label = container.querySelector<HTMLElement>(".status-label");
    expect(label?.textContent).toBe("Working");
    expect(label?.getAttribute("data-agent-phase")).toBe("finished");
    expect(label?.hasAttribute("title")).toBe(false);
  });

  it("renders a worker with no agent phase exactly as before", () => {
    const plain: Worker = { ...worker(), status: "working" };
    const { container } = render(WorkerRow, { worker: plain, onSelect: vi.fn() });
    const label = container.querySelector<HTMLElement>(".status-label");
    expect(label?.textContent).toBe("Working");
    expect(label?.hasAttribute("data-agent-phase")).toBe(false);
    expect(label?.hasAttribute("title")).toBe(false);
  });

  it("badges the computer a remote worker runs on", () => {
    const remote: Worker = {
      ...worker(),
      status: "working",
      host: { name: "studio", os: "macos", offlineSinceMs: null, ssh: null },
    };
    const { container } = render(WorkerRow, { worker: remote, onSelect: vi.fn() });
    const badge = container.querySelector<HTMLElement>(".worker-name .host-badge");
    expect(badge?.textContent).toBe("studio");
    expect(badge?.title).toBe("Runs on studio (macOS)");
    // A connected host is no warning: the badge stays plain.
    expect(badge?.classList.contains("away")).toBe(false);
  });

  it("renders no host badge for a worker on this computer", () => {
    const local: Worker = { ...worker(), status: "working", host: null };
    const { container } = render(WorkerRow, { worker: local, onSelect: vi.fn() });
    expect(container.querySelector(".host-badge")).toBeNull();
  });

  it("marks an active worker's away host and shows for how long", () => {
    const away: Worker = {
      ...worker(),
      status: "working",
      host: {
        name: "studio",
        os: "windows",
        offlineSinceMs: Date.now() - 125_000,
        ssh: "studio-ssh",
      },
    };
    const { container } = render(WorkerRow, { worker: away, onSelect: vi.fn() });
    const badge = container.querySelector<HTMLElement>(".worker-name .host-badge");
    expect(badge?.classList.contains("away")).toBe(true);
    expect(badge?.textContent?.replace(/\s+/g, " ").trim()).toMatch(/^studio · away \d+:\d{2}$/);
    expect(badge?.title).toBe("Runs on studio (Windows), Claude Code session over SSH studio-ssh");
  });

  it("keeps a finished worker's host badge plain while its host is away", () => {
    const merged: Worker = {
      ...worker(),
      status: "merged",
      host: { name: "studio", os: "macos", offlineSinceMs: Date.now() - 600_000, ssh: null },
    };
    const { container } = render(WorkerRow, { worker: merged, onSelect: vi.fn() });
    const badge = container.querySelector<HTMLElement>(".worker-name .host-badge");
    expect(badge?.textContent).toBe("studio");
    expect(badge?.classList.contains("away")).toBe(false);
  });
});
