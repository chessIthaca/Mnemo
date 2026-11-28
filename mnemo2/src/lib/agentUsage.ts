import type { WorkerAgent, WorkerStatus } from "./types";

/** Whether a worker in `status` is at work, so its agent's clock runs. */
export function agentRunning(status: WorkerStatus): boolean {
  return status === "working" || status === "fixing" || status === "dispatching";
}

/** A token count in compact form: 950, 12.3 k, 1.2 M, 3.4 B. */
export function formatCompactTokens(tokens: number): string {
  if (!Number.isFinite(tokens) || tokens < 1000) return String(Math.max(0, Math.round(tokens || 0)));
  const units: Array<[number, string]> = [
    [1e9, "B"],
    [1e6, "M"],
    [1e3, "k"],
  ];
  for (const [size, unit] of units) {
    if (tokens >= size) return `${(tokens / size).toFixed(1).replace(/\.0$/, "")} ${unit}`;
  }
  return String(tokens);
}

/** A dollar amount from micro-USD: $12.34, or <$0.01 for a spend under a cent. */
export function formatCostMicros(micros: number): string {
  const dollars = micros / 1_000_000;
  if (dollars > 0 && dollars < 0.01) return "<$0.01";
  return `$${dollars.toFixed(2)}`;
}

/** The cost part of an agent's usage line: the dollar amount, or why it is unknown. */
export function agentCostText(agent: WorkerAgent): string {
  if (agent.costMicros != null) return formatCostMicros(agent.costMicros);
  return agent.costNote ? `cost unknown (${agent.costNote})` : "cost unknown";
}

/** "in X · out Y · cache read Z · cache write W tokens · $C" for a Claude Code agent. */
export function agentUsageText(agent: WorkerAgent): string {
  const tokens = formatCompactTokens;
  return (
    `in ${tokens(agent.inputTokens)} · out ${tokens(agent.outputTokens)} · ` +
    `cache read ${tokens(agent.cacheReadTokens)} · cache write ${tokens(agent.cacheWriteTokens)} tokens · ` +
    agentCostText(agent)
  );
}
