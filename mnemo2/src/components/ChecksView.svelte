<script lang="ts">
  import { CircleCheck, CircleDashed, CircleX, LoaderCircle, Pause, Play } from "@lucide/svelte";
  import type { CheckActivity, CheckCommandResult, CheckRunKind, RunningCheck, RunningCommand } from "../lib/types";
  import ElapsedTime from "./ElapsedTime.svelte";

  /** What the machine's check runs are doing; null until the team reports it. */
  let { activity }: { activity: CheckActivity | null } = $props();

  const running = $derived(activity?.running ?? null);
  const queue = $derived(activity?.queue ?? []);
  const recent = $derived(activity?.recent ?? []);
  const empty = $derived(!running && queue.length === 0 && recent.length === 0);

  /** Whether the output tails follow new lines; the user pauses them to read. */
  let following = $state(true);
  let tailEls = $state<(HTMLPreElement | null)[]>([]);

  /**
   * The commands that run now, each with its own output: several at once in a
   * run with lanes. A host that predates lanes sends only the command that
   * started last.
   */
  function runningNow(run: RunningCheck): RunningCommand[] {
    if (run.runningCommands.length > 0) return run.runningCommands;
    if (run.commandIndex === null || run.command === null || finishedResult(run, run.command)) return [];
    return [
      {
        index: run.commandIndex,
        command: run.command,
        startedMs: run.commandStartedMs ?? run.startedMs,
        outputTail: run.outputTail,
      },
    ];
  }

  const tails = $derived(running ? runningNow(running) : []);

  $effect(() => {
    // Re-run on every new tail while following.
    void tails.map((tail) => tail.outputTail);
    if (!following) return;
    for (const el of tailEls) if (el) el.scrollTop = el.scrollHeight;
  });

  /** The result of a command that ended (matched by name: lanes end out of order). */
  function finishedResult(run: RunningCheck, command: string): CheckCommandResult | null {
    return run.finished.find((result) => result.command === command) ?? null;
  }

  function short(sha: string | null): string {
    return sha ? sha.slice(0, 8) : "";
  }

  function kindLabel(kind: CheckRunKind): string {
    if (kind === "train") return "Merge train";
    if (kind === "lead") return "Lead checkout";
    if (kind === "command") return "Lead run";
    return "Worker";
  }

  /** Who a run checks: the worker, the train's members, or the lead. */
  function who(kind: CheckRunKind, workerIds: string[]): string {
    if (kind === "lead" || kind === "command") return "lead";
    return workerIds.join(", ");
  }

  /** A run time as "850 ms", "12.4 s" or "3m 05s". */
  function duration(ms: number | null): string {
    if (ms === null) return "";
    if (ms < 1000) return `${ms} ms`;
    if (ms < 60_000) return `${(ms / 1000).toFixed(1)} s`;
    const seconds = Math.round(ms / 1000);
    return `${Math.floor(seconds / 60)}m ${String(seconds % 60).padStart(2, "0")}s`;
  }

  type Step = {
    command: string;
    state: "done" | "running" | "pending";
    result: CheckCommandResult | null;
    startedMs: number | null;
  };

  /** Each command of the running run, marked done, running or pending. */
  function steps(run: RunningCheck, now: RunningCommand[]): Step[] {
    return run.commands.map((command, index) => {
      const result = finishedResult(run, command);
      if (result) return { command, state: "done", result, startedMs: null };
      const live = now.find((tail) => tail.index === index);
      if (live) return { command, state: "running", result: null, startedMs: live.startedMs };
      return { command, state: "pending", result: null, startedMs: null };
    });
  }
</script>

<section class="checks-view" aria-label="Checks">
  {#if empty}
    <div class="checks-empty">
      <CircleDashed size={22} />
      <h2>No check runs yet</h2>
      <p>Mnemo's check runs on this machine show here: the one running now, the line behind it, and recent results.</p>
    </div>
  {:else}
    <section class="checks-section" aria-label="Now">
      <h2>Now</h2>
      {#if running}
        <div class="run-head">
          <span class="kind-badge" data-kind={running.kind}>{kindLabel(running.kind)}</span>
          <span class="run-who">{who(running.kind, running.workerIds)}</span>
          {#if running.kind === "train" && running.trainSha}
            <span class="sha" title="The merge commit the train checks">train {short(running.trainSha)}</span>
          {/if}
          {#if running.leadTip}
            <span class="sha" title="The lead tip the run stands on">lead {short(running.leadTip)}</span>
          {/if}
          {#if running.tip}
            <span class="sha" title="The worker tip the run checks">at {short(running.tip)}</span>
          {/if}
          <span class="run-clock"><ElapsedTime startedAtMs={running.startedMs} prefix="" title="Run time so far" /></span>
        </div>
        <ol class="command-list" aria-label="Commands">
          {#each steps(running, tails) as step, index (index)}
            <li class="command-row" data-state={step.state}>
              {#if step.state === "done"}
                {#if step.result?.status === "failed"}<CircleX size={13} />{:else}<CircleCheck size={13} />{/if}
              {:else if step.state === "running"}
                <LoaderCircle size={13} class="spin" />
              {:else}
                <CircleDashed size={13} />
              {/if}
              <code>{step.command}</code>
              <span class="command-meta">
                {#if step.state === "done"}
                  {step.result?.status} · {duration(step.result?.durationMs ?? null)}
                {:else if step.state === "running" && step.startedMs !== null}
                  running · <ElapsedTime startedAtMs={step.startedMs} prefix="" title="Command time so far" />
                {:else}
                  pending
                {/if}
              </span>
            </li>
          {/each}
        </ol>
        {#if tails.length === 0}
          <div class="tail-head">
            <span>Output</span>
            <button
              class="button button-quiet"
              type="button"
              aria-pressed={!following}
              onclick={() => (following = !following)}
            >
              {#if following}<Pause size={11} /> Pause scroll{:else}<Play size={11} /> Follow output{/if}
            </button>
          </div>
          <pre class="output-tail" aria-label="Output tail">{running.outputTail || "Waiting for output…"}</pre>
        {/if}
        {#each tails as tail, position (tail.index)}
          <div class="tail-head">
            <span>Output · {tail.command}</span>
            {#if tails.length > 1}
              <span class="tail-clock">
                <ElapsedTime startedAtMs={tail.startedMs} prefix="" title="Command time so far" />
              </span>
            {/if}
            {#if position === 0}
              <button
                class="button button-quiet"
                type="button"
                aria-pressed={!following}
                onclick={() => (following = !following)}
              >
                {#if following}<Pause size={11} /> Pause scroll{:else}<Play size={11} /> Follow output{/if}
              </button>
            {/if}
          </div>
          <pre
            class="output-tail"
            aria-label={tails.length === 1 ? "Output tail" : `Output tail of ${tail.command}`}
            bind:this={tailEls[position]}>{tail.outputTail || "Waiting for output…"}</pre>
        {/each}
      {:else}
        <p class="section-empty">No check run on this machine right now.</p>
      {/if}
    </section>

    <section class="checks-section" aria-label="Queue">
      <h2>Queue <span>{queue.length}</span></h2>
      {#if queue.length > 0}
        <ol class="queue-list">
          {#each queue as queued, index (`${queued.workerId ?? "lead"}-${queued.queuedMs}`)}
            <li class="queue-row">
              <span class="queue-pos">{index + 1}</span>
              <span class="kind-badge" data-kind={queued.kind}>{kindLabel(queued.kind)}</span>
              <span class="run-who">{queued.workerId ?? "lead"}</span>
              <span class="queue-wait">waiting <ElapsedTime startedAtMs={queued.queuedMs} prefix="" title="Time in line" /></span>
            </li>
          {/each}
        </ol>
      {:else}
        <p class="section-empty">Nothing waits in line.</p>
      {/if}
    </section>

    <section class="checks-section" aria-label="Recent">
      <h2>Recent <span>{recent.length}</span></h2>
      {#if recent.length > 0}
        <div class="recent-list">
          {#each recent as run (`${run.startedMs}-${run.finishedMs}-${run.workerIds.join(",")}`)}
            <details class="recent-run" data-result={run.result}>
              <summary>
                {#if run.result === "passed"}<CircleCheck size={13} />{:else}<CircleX size={13} />{/if}
                <span class="kind-badge" data-kind={run.kind}>{kindLabel(run.kind)}</span>
                <span class="run-who">{who(run.kind, run.workerIds)}</span>
                {#if run.kind === "train" && run.trainSha}<span class="sha">train {short(run.trainSha)}</span>{/if}
                {#if run.kind === "lead" && run.leadTip}<span class="sha">lead {short(run.leadTip)}</span>{/if}
                {#if run.tip}<span class="sha">at {short(run.tip)}</span>{/if}
                <span class="run-result">{run.result} · {duration(run.durationMs)}</span>
              </summary>
              {#if run.note}<p class="run-note">{run.note}</p>{/if}
              <ul class="recent-commands" aria-label="Commands">
                {#each run.commands as command, index (index)}
                  <li class="recent-command" data-status={command.status}>
                    <code>{command.command}</code>
                    <span class="command-meta">{command.status}{command.durationMs !== null ? ` · ${duration(command.durationMs)}` : ""}</span>
                    {#if command.detail && command.status !== "passed"}<span class="command-detail">{command.detail}</span>{/if}
                  </li>
                {/each}
              </ul>
            </details>
          {/each}
        </div>
      {:else}
        <p class="section-empty">No finished runs yet.</p>
      {/if}
    </section>
  {/if}
</section>

<style>
  .checks-view { display: flex; flex: 1; min-height: 0; flex-direction: column; gap: 18px; overflow-y: auto; padding: 16px 24px 24px; border-top: 1px solid var(--line); background: var(--canvas); }
  .checks-section h2 { display: flex; gap: 8px; align-items: baseline; margin: 0 0 8px; color: var(--muted); font-size: var(--text-meta); font-weight: 650; letter-spacing: 0.08em; text-transform: uppercase; }
  .checks-section h2 span { font-weight: 500; }
  .section-empty { margin: 0; color: var(--muted); font-size: var(--text-meta); }
  .run-head, .queue-row, .recent-run summary { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; }
  .kind-badge { padding: 2px 7px; border: 1px solid var(--line); border-radius: 7px; background: var(--surface); color: var(--ink-soft); font-size: var(--text-meta); font-weight: 600; }
  .kind-badge[data-kind="train"] { border-color: var(--accent); color: var(--accent); }
  .kind-badge[data-kind="command"] { border-color: var(--accent); color: var(--accent); }
  .run-who { color: var(--ink); font-weight: 600; }
  .sha { color: var(--muted); font-family: var(--font-mono); font-size: var(--text-meta); }
  .run-clock, .run-result { margin-left: auto; color: var(--ink-soft); font-size: var(--text-meta); font-variant-numeric: tabular-nums; }
  .command-list { margin: 10px 0; padding: 0; list-style: none; }
  .command-row { display: flex; align-items: center; gap: 8px; padding: 4px 0; color: var(--ink-soft); }
  .command-row[data-state="pending"] { color: var(--muted); }
  .command-row[data-state="running"] { color: var(--ink); }
  .command-row code, .recent-command code { overflow: hidden; font-family: var(--font-mono); font-size: var(--text-meta); text-overflow: ellipsis; white-space: nowrap; }
  .command-meta { margin-left: auto; color: var(--muted); font-size: var(--text-meta); white-space: nowrap; font-variant-numeric: tabular-nums; }
  .command-row :global(.spin) { animation: checks-spin 1s linear infinite; }
  @keyframes checks-spin { to { transform: rotate(360deg); } }
  .tail-head { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-top: 6px; color: var(--muted); font-size: var(--text-meta); }
  .tail-head > span:first-child { overflow: hidden; min-width: 0; text-overflow: ellipsis; white-space: nowrap; }
  .tail-clock { margin-left: auto; font-variant-numeric: tabular-nums; }
  .output-tail { max-height: 320px; margin: 6px 0 0; overflow: auto; padding: 10px 12px; border: 1px solid var(--line); border-radius: 8px; background: var(--surface); color: var(--ink-soft); font-family: var(--font-mono); font-size: var(--text-meta); line-height: 1.45; white-space: pre-wrap; word-break: break-word; }
  .queue-list { margin: 0; padding: 0; list-style: none; }
  .queue-row { padding: 5px 0; border-bottom: 1px solid var(--line); }
  .queue-pos { min-width: 18px; color: var(--muted); font-size: var(--text-meta); font-variant-numeric: tabular-nums; }
  .queue-wait { margin-left: auto; color: var(--ink-soft); font-size: var(--text-meta); }
  .recent-list { display: flex; flex-direction: column; gap: 6px; }
  .recent-run { padding: 6px 10px; border: 1px solid var(--line); border-radius: 8px; background: var(--surface); }
  .recent-run summary { cursor: pointer; list-style: none; }
  .recent-run[data-result="passed"] summary > :global(svg:first-child) { color: var(--accent); }
  .run-note { margin: 6px 0 0; color: var(--ink-soft); font-size: var(--text-meta); }
  .recent-commands { margin: 8px 0 2px; padding: 0; list-style: none; }
  .recent-command { display: flex; flex-wrap: wrap; align-items: center; gap: 4px 8px; padding: 3px 0; }
  .command-detail { flex-basis: 100%; color: var(--muted); font-size: var(--text-meta); }
  .checks-empty { display: grid; place-items: center; gap: 8px; padding: 50px 20px; color: var(--muted); text-align: center; }
  .checks-empty h2 { margin: 0; color: var(--ink-soft); font-family: var(--font-prose); font-size: var(--text-page); font-weight: 500; }
  .checks-empty p { max-width: 420px; margin: 0; font-size: var(--text-meta); }
  @container control-room (max-width: 760px) {
    .checks-view { padding: 12px 16px 18px; }
  }
</style>
