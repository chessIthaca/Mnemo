/** One worker as `mnemo2-mcp team-summary --json` reports it. */
export type SummaryWorker = {
  id: string
  name: string
  model: string
  model_short: string
  tier: string | null
  status: string
  /** A Claude Code agent worker's agent phase, else null or absent (newer hosts only). */
  agent_phase?: string | null
  needs_you: boolean
  elapsed_ms: number
  /** Epoch ms of the worker's last activity (newer hosts only). */
  last_activity_ms?: number
}

/** The whole `team-summary` answer for the session's project. */
export type Summary = {
  workers: SummaryWorker[]
  open_plans: number
  running: number
  waiting: number
}

declare module 'claude-code' {
  interface PluginState {
    'mnemo-workers': { summary: Summary | null }
  }
}
