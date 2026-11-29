<script lang="ts">
  import { formatAgo } from "../lib/elapsed";
  import type { WorkerAgent } from "../lib/types";
  import ElapsedTime from "./ElapsedTime.svelte";

  /**
   * A Claude Code agent run's time, from its transcript: while it runs, a
   * live clock from the run's first line and how long ago it last wrote;
   * once it has finished, the run's total time up to its last write.
   */
  let { agent, running }: { agent: WorkerAgent; running: boolean } = $props();
  const live = $derived(running && !agent.finished);
</script>

{#if agent.startedMs == null}<span class="agent-run-time">—</span>{:else if live}<span class="agent-run-time"
    ><ElapsedTime startedAtMs={agent.startedMs} prefix="" title="Agent run time" />{#if agent.lastActivityMs != null}
      · last activity {formatAgo(agent.lastActivityMs)}{/if}</span
  >{:else}<span class="agent-run-time"
    ><ElapsedTime
      startedAtMs={agent.startedMs}
      endedAtMs={Math.max(agent.startedMs, agent.lastActivityMs ?? agent.startedMs)}
      prefix=""
      title="Agent run time"
    /></span
  >{/if}

<style>
  .agent-run-time { white-space: nowrap; }
</style>
