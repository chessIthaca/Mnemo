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

/** The check run Mnemo2 is running now, as `team-summary` reports it (newer hosts only). */
export type SummaryLeadCheck = {
  kind: 'lead' | 'train' | 'worker'
  worker_ids: string[]
  command: string | null
  command_number: number | null
  commands: number
  started_ms: number
}

/** One open plan's next step when it waits on the lead (newer hosts only). */
export type SummaryLeadStep = {
  plan_id: string
  plan_title: string
  step: number
  steps: number
  header: string | null
}

/** The lead's own work: its running check, queued checks and waiting plan steps (newer hosts only). */
export type SummaryLead = {
  check: SummaryLeadCheck | null
  queued: number
  steps: SummaryLeadStep[]
}

/** The whole `team-summary` answer for the session's project. */
export type Summary = {
  workers: SummaryWorker[]
  open_plans: number
  running: number
  waiting: number
  /** The lead's own work (newer hosts only; absent on older hosts). */
  lead?: SummaryLead
}

declare module 'claude-code' {
  interface PluginState {
    'mnemo-workers': { summary: Summary | null }
  }
}
