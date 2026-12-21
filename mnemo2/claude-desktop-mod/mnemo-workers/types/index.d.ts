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

/** One command of a check run, as `team-summary` reports it (newer hosts only). */
export type SummaryCommand = {
  command: string
  /** `passed`, `failed`, `flaky` or `skipped`. */
  status: 'passed' | 'failed' | 'flaky' | 'skipped'
  /** How long it ran in ms; null for a command that did not run. */
  duration_ms: number | null
}

/** The check run Mnemo2 is running now, as `team-summary` reports it (newer hosts only). */
export type SummaryLeadCheck = {
  kind: 'lead' | 'train' | 'worker' | 'command'
  worker_ids: string[]
  command: string | null
  command_number: number | null
  commands: number
  started_ms: number
  /** The last lines of the run's output, newest last (newer hosts only). */
  output_tail?: string
  /** The commands of the run that already ended, in order (newer hosts only). */
  finished?: SummaryCommand[]
}

/** The newest finished check run, as `team-summary` reports it (newer hosts only). */
export type SummaryLastRun = {
  kind: 'lead' | 'train' | 'worker' | 'command'
  worker_ids: string[]
  /** `passed`, `failed`, `cancelled`, or `error`. */
  result: 'passed' | 'failed' | 'cancelled' | 'error'
  started_ms: number
  finished_ms: number
  duration_ms: number
  commands: SummaryCommand[]
  note: string | null
}

/** The Mnemo rebuild log as the mod last read it while Mnemo2 was down. */
export type RebuildView = {
  /** The log's last lines, oldest first, blank lines dropped. */
  lines: string[]
  /** The log's last non-empty line, for the band. */
  lastLine: string
  /** Whether the last line says the rebuild is running, done or failed. */
  state: 'running' | 'done' | 'failed'
  /** The log's size in bytes and mtime in ms when it was read, for the dedup key. */
  size: number
  mtimeMs: number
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
  /** How many open plans wait on the lead, all of them; `steps` lists at most five (newer hosts only). */
  waiting_plans?: number
  /** The newest finished check run (newer hosts only). */
  last?: SummaryLastRun | null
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
    'mnemo-workers': { summary: Summary | null; rebuild: RebuildView | null }
  }
}
