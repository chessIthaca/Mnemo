import type { ExternalLeadState } from "./externalLeadEngine";
import type { IndexingSnapshot } from "./indexingEngine";
import type { BoardPlan } from "./boardState";
import type { WorkerDeletionPreview } from "./teamState";
import type { TraceEntry } from "./trace";

export type Route = "start" | "lead" | "team" | "cost" | "plans";

export type WorkbenchTab =
  | "browser"
  | "diff"
  | "plan"
  | "files"
  | "git"
  | "trace"
  | "graph"
  | "memory"
  | "quality";

/** One "open this file" request handed from another view to the Files tab. */
export interface WorkbenchFileRequest {
  /** The project-relative path to read. */
  path: string;
  /** The 1-based line to reveal, or null to open the file at the top. */
  line: number | null;
}

export type TeamFilter = "all" | "needs" | "active" | "done";

/** Which view Mission Control shows: the worker board or the machine's check runs. */
export type MissionView = "workers" | "checks";

/** What a check run checks: one worker, a merge train of workers, the lead checkout, or a lead_run command. */
export type CheckRunKind = "worker" | "train" | "lead" | "command" | (string & {});

/** One command of a check run, as the Checks view shows it. */
export interface CheckCommandResult {
  command: string;
  /** "passed", "failed", "skipped", or "flaky" (passed on its one rerun). */
  status: string;
  /** How long it ran; null for a command that did not run. */
  durationMs: number | null;
  /** The skip reason, the flaked tests, or the failure's headline. */
  detail: string | null;
}

/** One command that runs now, with its own live output. */
export interface RunningCommand {
  /** Its place in the run's command list. */
  index: number;
  command: string;
  startedMs: number;
  /** The last lines of its output. */
  outputTail: string;
}

/** The check run on this machine now. */
export interface RunningCheck {
  kind: CheckRunKind;
  /** The worker, or a train's members in queue order; empty for the lead. */
  workerIds: string[];
  tip: string | null;
  trainSha: string | null;
  leadTip: string | null;
  startedMs: number;
  /** Every command this run runs, in order. */
  commands: string[];
  /** The command that started last; null before the first one starts. */
  commandIndex: number | null;
  command: string | null;
  commandStartedMs: number | null;
  /** The last lines of the output of the command that started last. */
  outputTail: string;
  /** Every command that runs now (several at once in a run with lanes), in the order they started. */
  runningCommands: RunningCommand[];
  /** The commands that ended, in the order they ended. */
  finished: CheckCommandResult[];
}

/** One run waiting in the machine's line. */
export interface QueuedCheck {
  /** The worker; null for the lead checkout. */
  workerId: string | null;
  kind: CheckRunKind;
  queuedMs: number;
}

/** One finished check run. */
export interface CheckRunSummary {
  kind: CheckRunKind;
  workerIds: string[];
  tip: string | null;
  trainSha: string | null;
  leadTip: string | null;
  startedMs: number;
  finishedMs: number;
  durationMs: number;
  /** "passed", "failed", or "error" (the commands could not run). */
  result: string;
  commands: CheckCommandResult[];
  note: string | null;
}

/** What the machine's check runs are doing: now, the line, and recent results. */
export interface CheckActivity {
  running: RunningCheck | null;
  queue: QueuedCheck[];
  /** Newest first. */
  recent: CheckRunSummary[];
}

export type WorkerStatus =
  | "dispatching"
  | "working"
  | "needs_you"
  | "idle"
  | "paused"
  | "interrupted"
  | "completed"
  | "stopped"
  | "in_review"
  | "fixing"
  | "merging"
  | "merged"
  | "conflict"
  | "failed"
  | "cancelled";

/** What a running worker is doing right now, derived from its streamed events. */
export type WorkerPhase = "starting" | "thinking" | "writing" | "tool" | "waiting";

/**
 * The phase of a worker's Claude Code agent, derived by the host at snapshot
 * time and never persisted: "awaiting_launch" until the lead launches its
 * Agent, "running" while it works, "stalled" after ten silent minutes, and
 * "finished" for the moment between the agent ending and Mnemo finishing the
 * worker.
 */
export type WorkerAgentPhase = "awaiting_launch" | "running" | "stalled" | "finished" | "waiting_on_lead";

/** The live activity of one running worker: its phase, and how long it has been going on. */
export interface WorkerActivity {
  phase: WorkerPhase;
  /** The tool the worker is running, when `phase === "tool"`. */
  toolName: string | null;
  /**
   * The running call's argument JSON, accumulated from its
   * `tool_call_arg_delta` fragments: what the call is FOR (a Bash call's
   * `description`, a shell call's `purpose`), so the status line can say
   * "Running the workspace tests…" instead of "Running Bash…". Null outside a
   * tool phase.
   */
  toolArgs: string | null;
  /** When the current turn began (ms epoch); null until the turn's `started` event arrives. */
  turnStartedAtMs: number | null;
  /** When the current phase began (ms epoch). */
  phaseSinceMs: number;
}

export const workerStatusLabel: Record<WorkerStatus, string> = {
  dispatching: "Dispatching",
  working: "Working",
  needs_you: "Needs you",
  idle: "Idle",
  paused: "Paused",
  interrupted: "Interrupted",
  completed: "Completed",
  stopped: "Stopped",
  in_review: "In review",
  fixing: "Fixing",
  merging: "Merging",
  merged: "Landed",
  conflict: "Conflict",
  failed: "Failed",
  cancelled: "Cancelled",
};

/**
 * A worker's status as shown: a landed merge that was later reverted reads
 * "Reverted". An audit's report ends its job: while the lead adjudicates it the
 * status reads "Reported", and once Mnemo closes the used audit (it stops the
 * session) it reads "Audit used" instead of a bare "Stopped". A ledger written
 * before `report_delivered` existed records a finished audit as `completed`
 * (record.rs `audit_finished`), so that status counts as reported too.
 */
export function workerStatusText(
  worker: Pick<Worker, "status" | "merge" | "kind" | "reportDelivered">,
): string {
  const reportedAudit =
    worker.kind === "audit" && (worker.reportDelivered === true || worker.status === "completed");
  if (reportedAudit && worker.status === "completed") return "Reported";
  if (reportedAudit && worker.status === "stopped") return "Audit used";
  return worker.status === "merged" && worker.merge?.revertCommit ? "Reverted" : workerStatusLabel[worker.status];
}

/**
 * The status line Mission Control shows for a Claude Code agent worker: its
 * agent phase in place of the plain worker status, or null when the ordinary
 * status text shows instead (a worker without a phase is not an agent worker).
 */
export function workerAgentPhaseText(phase: WorkerAgentPhase | null | undefined): string | null {
  switch (phase) {
    case "awaiting_launch":
      return "Waiting for Claude Code agent";
    case "running":
      return "Claude Code agent running";
    case "stalled":
      return "Claude Code agent silent for 10+ min";
    case "finished":
      return "Claude Code agent finished its turn";
    case "waiting_on_lead":
      return "Waiting on the lead's answer";
    default:
      return null;
  }
}

export type StepStatus = "done" | "active" | "queued" | "failed";

export interface TimelineStep {
  id: string;
  label: string;
  detail: string;
  status: StepStatus;
  time?: string;
}

export type TaskWorkflowStepId = "brief" | "implement" | "verify" | "review" | "merge";
export type TaskWorkflowStepStatus = "done" | "active" | "pending" | "blocked";
export type TaskWorkflowState = "active" | "blocked" | "done" | "cancelled";

export interface TaskWorkflowStep {
  id: TaskWorkflowStepId;
  label: string;
  status: TaskWorkflowStepStatus;
  detail: string;
}

export interface TaskWorkflow {
  current: TaskWorkflowStepId;
  state: TaskWorkflowState;
  steps: TaskWorkflowStep[];
}

export interface Project {
  id: string;
  name: string;
  path: string;
  branch: string;
  leadModel: string;
  description: string;
  lastSession: string;
  workerSlots: number;
  /** How many finished worker sessions the project keeps (0–100, default 5). */
  finishedKept: number;
  available?: boolean;
  unfinishedWorkers?: number;
  reviewWorkers?: number;
  budgetSpent?: number;
  budgetLimit?: number;
}

export interface Check {
  name: string;
  status: "passed" | "running" | "failed";
  detail: string;
  tip?: string;
}

export interface Finding {
  id: string;
  severity: "high" | "low";
  title: string;
  detail: string;
  file: string;
  line: number;
  status: "open" | "fixed" | "wontfix";
  fixCommit?: string;
  evidence?: string;
  justification?: string;
}

/** How much independent scrutiny a change needs before it may merge. */
export type ReviewRisk = "standard" | "high";

/** Whether a worker implements the brief or audits another worker's branch. */
export type WorkerKind = "implementation" | "audit";

/**
 * The structured, intent-driven review the lead records with every review.
 *
 * Legacy review records carry no evidence at all. The UI treats that as
 * "recorded before structured evidence existed" (a fresh review is required
 * before merge) rather than as an empty pass.
 */
export interface ReviewEvidence {
  unanchoredPass: boolean;
  intent: string;
  execution: string;
  integration: string;
  testQuality: string;
  residualRisk: string;
  independentReviewerId?: string;
  auditAdjudication?: string;
}

/** The durable review of one exact worker tip. */
export interface ReviewRecord {
  summary: string;
  tip: string;
  reviewedAtMs: number;
  evidence?: ReviewEvidence;
}

export interface WorkerMessage {
  id: string;
  kind?: "message";
  /** "harness" marks a harness note injected into the worker's context. */
  from: "worker" | "lead" | "harness";
  body: string;
  time: string;
}

/** A provider or runtime error in a worker's live stream, shown in its thread. */
export interface WorkerErrorEntry {
  id: string;
  kind: "error";
  time: string;
  /** The provider's or runtime's error text. */
  body: string;
  /** True while the worker retries the request: a muted note that clears once the stream resumes. */
  retrying: boolean;
}

/** A muted note recording a live model switch the user made mid-run. */
export interface WorkerModelSwitchEntry {
  id: string;
  kind: "model_switch";
  time: string;
  /** The `endpoint/model` spec the user moved this worker to. */
  model: string;
  /** The note's text; "Now running on …" once the switched model serves a request. */
  body: string;
  /** True once the kernel's model_changed event reports this model serving. */
  applied: boolean;
}

/** One item of a worker's thread: a Markdown message, a tool activity, a live error, or a model-switch note. */
export type WorkerThreadEntry =
  | WorkerMessage
  | WorkerErrorEntry
  | WorkerModelSwitchEntry
  | Extract<LeadEntry, { kind: "tool" }>;

export interface DiffStats {
  files: number;
  additions: number;
  deletions: number;
}

export interface MergeRecord {
  id: string;
  workerId: string;
  commit: string;
  branch: string;
  target: string;
  files: number;
  additions: number;
  deletions: number;
  checks: string[];
  reviewSummary: string;
  model: string;
  tokens: number;
  cost: number | null;
  time: string;
  revertCommit?: string;
}

/** Who sent a message to a worker: Claude Code through MCP, the built-in lead, the user in mission control, or Mnemo2 itself. */
export type InboxSender = "external_lead" | "lead" | "user" | "mnemo" | "claude_agent";

/** The form a message to a worker was delivered in: a fresh prompt, a mid-turn steer, a route-fix brief, or a fix request. */
export type InboxKind = "prompt" | "steer" | "brief" | "fix" | "progress";

/** One message a worker received, from the durable inbox ledger. */
export interface InboxEntry {
  sender: InboxSender;
  kind: InboxKind;
  text: string;
  /** Epoch milliseconds — when the message was recorded. */
  atMs: number;
}

/**
 * The one dispatch-time routing decision persisted with a worker (plan
 * 2ba2168a, design §4.7): what the routing hint voted for, at what share,
 * whether it cleared the gate, who chose the tier that ran, and the one
 * nudge sent.
 */
export interface WorkerRouting {
  /** The tier the routing hint (kNN over past outcomes) voted for, when it voted. */
  hint_tier: string | null;
  /** The hint's share (0-1). */
  confidence: number | null;
  /** Whether the hint cleared the share gate. */
  cleared: boolean;
  /** The tier the lead passed or the mode fell back to, when one was used. */
  lead_tier: string | null;
  /** Who selected the running tier: `lead`, `knn`, `lead_override` or `fallback`; old records may say `laya`. */
  routed_by: string;
  /** The tier the worker actually started on at dispatch. */
  ran_tier: string | null;
  /** The tier the one nudge suggested, if any. */
  nudged: string | null;
}

/** A registered Claude Code agent as the worker panel shows it. */
export interface WorkerAgent {
  id: string;
  /** The agent's transcript file, when Mnemo has found it. */
  transcript: string | null;
  /** When the transcript last changed (ms epoch); null before it exists. */
  lastActivityMs: number | null;
  toolCalls: number;
  tokens: number;
  /** The tokens by kind, each assistant message counted once. */
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  /** When the current run's first transcript line was written (ms epoch); null before one. */
  startedMs: number | null;
  /** The run's cost in micro-USD; null when a model in it has no price. */
  costMicros: number | null;
  /** Why the cost is unknown ("claude-x not priced"); null when it is known. */
  costNote: string | null;
  finished: boolean;
  /** Working with a silent transcript for ten minutes. */
  stalled: boolean;
}

/**
 * The other computer a worker runs on, from the team snapshot's `remote`:
 * its display name and OS, the Unix millisecond its link was first seen down
 * (null while it is connected), and the SSH connection a Claude Code agent
 * worker's session starts on (null for a Mnemo worker).
 */
export interface WorkerHost {
  name: string;
  os: string;
  offlineSinceMs: number | null;
  ssh: string | null;
}

export interface Worker {
  id: string;
  name: string;
  initials: string;
  hue: number;
  task: string;
  summary: string;
  status: WorkerStatus;
  /** The failure text from the worker's record, shown when it failed; null otherwise. */
  error: string | null;
  model: string;
  /** The `endpoint/model` spec the worker was given; null = the configured default. */
  modelSpec?: string | null;
  /**
   * True when the worker runs as a Claude Code agent instead of a Mnemo
   * session: the tier's Mnemo model never ran, so `model` reads
   * `claude-code/<agent>` and the model picker is locked.
   */
  runsAsAgent?: boolean;
  /** The model tier it was dispatched or moved by, when one was used. */
  tier?: string;
  /** The worker's chosen reasoning effort, when one was set. */
  reasoningEffort?: string;
  /** The dispatch-time routing decision, when the dispatch recorded one. */
  routing?: WorkerRouting | null;
  branch: string;
  worktree: string;
  /** The other computer this worker runs on; null when it runs on this one. */
  host?: WorkerHost | null;
  files: string[];
  tokens: number;
  cost: number | null;
  elapsed: string;
  turns: number;
  compacting?: boolean;
  progress: number;
  lastActivity: string;
  /** When the worker was created (ms epoch); live rows tick their timer from this. */
  createdAtMs: number;
  /** What the worker is doing right now, while it runs; null when it is not running. */
  activity: WorkerActivity | null;
  needsYou: boolean;
  /** Implementation workers own the brief; audit workers only review one tip. */
  kind: WorkerKind;
  /** Risk assigned at dispatch; high-risk reviews need an independent audit. */
  reviewRisk: ReviewRisk;
  /** For an audit worker: the worker whose branch/tip it inspects. */
  auditTarget?: string;
  /** For an audit worker: the exact implementation tip it inspected. */
  auditTip?: string;
  /** True once an audit worker delivered its report; its job is over. */
  reportDelivered?: boolean;
  fixerFindingId?: string;
  /** The board plan this worker's task belongs to. */
  planId?: string | null;
  /** The 0-based step of that plan. */
  planStep?: number | null;
  checks: Check[];
  findings: Finding[];
  review?: ReviewRecord;
  messages: WorkerThreadEntry[];
  /**
   * Every message this worker received, oldest first, from the durable
   * inbox ledger — who sent it, in what form, and when. Empty when the
   * ledger predates sender recording.
   */
  inbox: InboxEntry[];
  /** A worker that runs as a Claude Code agent: where its log is and how it is doing. */
  agent?: WorkerAgent;
  /** Its Claude Code agent's derived phase; absent (or null) for every other worker. */
  agentPhase?: WorkerAgentPhase | null;
  screenshots: string[];
  timeline: TimelineStep[];
  diff: DiffStats;
  merge?: MergeRecord;
}

/** The displayable result of one real tool call. */
export interface LeadToolResult {
  success: boolean;
  output: string;
  data?: unknown;
}

/** The unsent composer draft, kept in store state so navigation preserves it. */
export interface LeadDraft {
  text: string;
  images: string[];
}

export type LeadEntry =
  | {
      id: string;
      kind: "message";
      time: string;
      author: "lead" | "user";
      body: string;
      /** Attachment data URLs that accompanied a user message. */
      images?: string[];
    }
  | {
      id: string;
      kind: "tool";
      time: string;
      toolCallId: string;
      toolName: string;
      /** The streamed JSON argument string, shown verbatim as text. */
      arguments: string;
      /** Live output kept from a running tool (tail-bounded by the reducer). */
      liveOutput: string;
      /** The provider's stream index, used to route argument fragments. */
      streamIndex?: number;
      /** Observed tool-start time in Unix epoch milliseconds. */
      startedAtMs?: number;
      /** Observed result time in Unix epoch milliseconds. */
      endedAtMs?: number;
      result: LeadToolResult | null;
    }
  | {
      id: string;
      kind: "spawn";
      time: string;
      title: string;
      body: string;
      workerIds: string[];
    }
  | {
      id: string;
      kind: "team-message";
      time: string;
      /** When it happened (Unix ms), used to place it in the lead chat. */
      atMs?: number;
      workerId: string;
      /** The worker's name when this was recorded. */
      workerName?: string;
      body: string;
    }
  | {
      id: string;
      kind: "review";
      time: string;
      /** When it happened (Unix ms), used to place it in the lead chat. */
      atMs?: number;
      workerId: string;
      /** The worker's name when this was recorded. */
      workerName?: string;
      title: string;
      body: string;
    }
  | {
      id: string;
      kind: "merge";
      time: string;
      /** When it happened (Unix ms), used to place it in the lead chat. */
      atMs?: number;
      workerId: string;
      /** The worker's name when this was recorded. */
      workerName?: string;
      record: MergeRecord;
    };

export interface PlanItem {
  id: string;
  title: string;
  detail: string;
  owner: string;
  status: StepStatus;
}

export interface DiffLine {
  type: "add" | "remove" | "context" | "hunk";
  text: string;
  old_line?: number | null;
  new_line?: number | null;
}

export interface DiffFile {
  path: string;
  old_path?: string | null;
  additions: number;
  deletions: number;
  lines: DiffLine[];
  binary?: boolean;
  truncated?: boolean;
  sensitive?: boolean;
}

/** A real Git delta, including totals for content outside the bounded preview. */
export interface DiffSnapshot {
  worker_id: string;
  branch: string;
  target: string;
  base: string;
  tip: string;
  files: DiffFile[];
  total_files: number;
  total_additions: number;
  total_deletions: number;
  truncated: boolean;
}

/**
 * How loud a popup is: `error` for something that failed or was refused — an
 * exception, a missing host or runtime, an unknown target, an invalid value —
 * and `info` for a confirmation, a neutral notice, or a hint about doing
 * something first.
 *
 * An error toast stays until it is dismissed or 12 s pass (and pauses while the
 * pointer rests on it); an info toast clears itself after 4.2 s. Both kinds are
 * appended to the UI log, so nothing is lost when one disappears.
 */
export type ToastLevel = "info" | "error";

export interface ToastMessage {
  id: number;
  message: string;
  level: ToastLevel;
}

/** One configured lead model, as returned by the native runtime. */
export interface LeadModel {
  endpoint: string;
  model: string;
  /** The explicit `endpoint/model` spec the engine runs. */
  spec: string;
  is_default: boolean;
  /** Reasoning efforts this model accepts; empty = it takes none. */
  reasoning_efforts?: string[];
  /** The effort it runs at when none is chosen. */
  default_effort?: string | null;
}

/** The UI's answer to a native `ask_user` question. */
export type LeadAnswerInput =
  | { kind: "choice"; index: number }
  | { kind: "freeform"; text: string };

/** A pending interaction reported by the headless session snapshot. */
export interface LeadPendingInteraction {
  kind: "approval" | "question" | "host_tool_call" | "policy_hook" | (string & {});
  request_id?: string;
  question_id?: string;
  call_id?: string;
  hook_id?: string;
  tool_call_id?: string;
  tool_name?: string;
  question?: string;
  options?: { label: string; description?: string | null }[];
  [key: string]: unknown;
}

export interface LeadTranscriptToolCall {
  id: string;
  name: string;
  arguments: string;
}

export interface LeadTranscriptMessage {
  role: string;
  content: unknown;
  tool_calls?: LeadTranscriptToolCall[];
  tool_call_id?: string | null;
  name?: string | null;
  /** Whether the tool message reports a failed call (absent on old history). */
  tool_is_error?: boolean;
}

export interface LeadTranscript {
  messages: LeadTranscriptMessage[];
}

export interface LeadPlanStep {
  index: number;
  text: string;
  header?: string | null;
  done: boolean;
}

/** The active plan from this lead session's own plans directory. */
export interface LeadPlan {
  id: string;
  title: string;
  goal: string;
  steps: LeadPlanStep[];
}

/** The lead state returned by `lead_open`, `lead_snapshot`, and `lead_set_model`. */
export interface LeadSnapshot {
  generation: number;
  model: string | null;
  model_id: string | null;
  reasoning_effort?: string | null;
  models: LeadModel[];
  default_model: string | null;
  transcript: LeadTranscript;
  plan?: LeadPlan | null;
  used_tokens: number;
  max_tokens: number;
  pending: LeadPendingInteraction | null;
  busy: boolean;
}

/** The serialized inner agent event. */
export interface LeadAgentEvent {
  kind: string;
  text?: string;
  model?: string;
  message?: string;
  error?: string;
  retrying?: boolean;
  tool_name?: string;
  tool_call_id?: string;
  call_id?: string;
  id?: string;
  name?: string;
  request_id?: string;
  index?: number;
  fragment?: string;
  args?: unknown;
  stream?: string;
  result?: { success?: boolean; output?: unknown; data?: unknown; [key: string]: unknown };
  question_id?: string;
  question?: string;
  options?: { label: string; description?: string | null }[];
  [key: string]: unknown;
}

export interface LeadSessionEvent {
  agent: number;
  event: LeadAgentEvent;
  rates?: unknown;
}

/** One event envelope emitted on `mnemo2://lead-event`. */
export interface LeadEvent {
  generation: number;
  event: LeadSessionEvent;
}

export type LeadConnectionMode = "mock" | "native";
export type LeadConnectionStatus = "idle" | "opening" | "ready" | "error";

/** Frontend state for the real lead connection. */
export interface LeadRuntimeInfo {
  mode: LeadConnectionMode;
  status: LeadConnectionStatus;
  generation: number;
  busy: boolean;
  error: string | null;
  /** Whether the provider is automatically retrying the current error. */
  errorRetrying: boolean;
  model: string | null;
  modelId: string | null;
  /** The lead's chosen reasoning effort; null = the model's default. */
  reasoningEffort: string | null;
  models: LeadModel[];
  defaultModel: string | null;
  pending: LeadPendingInteraction | null;
  usedTokens: number;
  maxTokens: number;
  /** Per-role context breakdown from the last `context_usage` event; null when unknown. */
  contextBreakdown: { system: number; user: number; assistant: number; tool: number } | null;
  /** Whether the lead's context is currently being compacted. */
  compacting: boolean;
  /** Observed start of the active turn; null while idle or unknown on restore. */
  turnStartedAtMs: number | null;
  streamingEntryId: string | null;
}

export interface ProjectConflict {
  projectId: string;
  pid: number;
  startedAt: number | null;
}

/** Durable per-project usage aggregate behind the header cost metric. */
export interface ProjectUsage {
  /** Uncached input tokens (prompt tokens minus cached tokens). */
  inputTokens: number;
  /** Cached input tokens, counted separately from uncached input. */
  cachedTokens: number;
  /** Completion output tokens. */
  outputTokens: number;
  /** Estimated cost in integer micro-USD for priced usage only. */
  costMicros: number;
  /** Models with recorded usage but no configured or vendor price. */
  unpricedModels: string[];
}

/** One worker's row in the open deletion sheet. */
export interface WorkerDeletionRow {
  workerId: string;
  name: string;
  /** The worker's finished preview; null while its checks still run. */
  preview: WorkerDeletionPreview | null;
  /** Why this worker's deletion failed; null unless it failed. */
  error: string | null;
  /** The worker was deleted. */
  deleted: boolean;
}

/** An open worker-deletion sheet: rows stream in per worker. */
export interface WorkerDeletionRequest {
  /** "checking" while previews stream in, "ready" once every worker is checked, "deleting" while workers are removed. */
  phase: "checking" | "ready" | "deleting";
  rows: WorkerDeletionRow[];
}

export interface AppState {
  route: Route;
  projectId: string | null;
  projects: Project[];
  workers: Worker[];
  leadEntries: LeadEntry[];
  /** Unsent composer text and attachments for the open project. */
  leadDraft: LeadDraft;
  leadRuntime: LeadRuntimeInfo;
  selectedWorkerId: string | null;
  teamPeekOpen: boolean;
  teamFilter: TeamFilter;
  /** Real live-worker cap reported by the native team runtime. */
  teamSlots: number;
  /** Real count of live worker sessions. */
  teamActive: number;
  /** Durable per-project usage, including the lead and deleted workers. */
  projectUsage: ProjectUsage;
  /** Which Mission Control view is open; absent means the worker board. */
  missionView?: MissionView;
  /** The machine's check runs (memory only on the host); null until the team reports them. */
  checkActivity?: CheckActivity | null;
  workbenchOpen: boolean;
  workbenchTab: WorkbenchTab;
  workbenchWidth: number;
  /** The dragged width of the wide panel tabs (Trace, Graph, Memory); null follows the window. */
  workbenchWideWidth: number | null;
  /** Worker whose output streams in the lead-side panel; null when closed. */
  workerPanelId: string | null;
  browserUrl: string;
  browserTitle: string;
  browserLoading: boolean;
  browserSupported: boolean | null;
  browserError: string | null;
  browserImage: { dataUrl: string; label: string } | null;
  plan: LeadPlan | null;
  planItems: PlanItem[];
  /** Every plan on the board (open first), from the native host. */
  board: BoardPlan[];
  diff: DiffSnapshot | null;
  diffFiles: DiffFile[];
  diffWorkerId: string | null;
  diffLoading: boolean;
  diffError: string | null;
  projectConflict: ProjectConflict | null;
  /** The open project's startup code-index and memory passes. */
  indexing: IndexingSnapshot | null;
  /** Whether Claude Code leads the open project through the mnemo plugin. */
  externalLead: ExternalLeadState;
  cleanupProjectId: string | null;
  cleanupBusy: boolean;
  /** An open worker-deletion confirmation with what each delete removes. */
  workerDeletion: WorkerDeletionRequest | null;
  closeProjectPending: boolean;
  newProjectParent: string | null;
  creatingProject: boolean;
  toast: ToastMessage | null;
  /** Saved mission-control worker-list width; null keeps the default split. */
  boardWidth: number | null;
  /** Filter hand-over planted by openTrace for the panel's Trace tab to consume. */
  traceEntry: TraceEntry | null;
  /** Plan hand-over planted by openPlanDocument for the Plans tab to consume. */
  planDocumentId: string | null;
  /** File hand-over planted by openFileInWorkbench for the Files tab. */
  workbenchFile: WorkbenchFileRequest | null;
}
