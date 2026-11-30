import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { isTauriRuntime } from "./runtime";
import type {
  TeamCheckActivity,
  TeamDeleteOutcome,
  TeamEvent,
  TeamFinding,
  TeamMessage,
  TeamReviewEvidence,
  TeamSnapshot,
  TeamWorkerRecord,
  WorkerDeletionPreview,
} from "./teamState";

/** The channel emitted by the native team runtime. */
export const TEAM_EVENT_CHANNEL = "mnemo2://team-event";

/**
 * The channel (no payload) signalling that the host saved the worker ledger. A
 * Claude Code agent worker changes its record without any team event, so the
 * window resyncs its worker list on this.
 */
export const TEAM_CHANGED_CHANNEL = "mnemo2://team-changed";

/** The channel carrying what the machine's check runs are doing (the Checks view). */
export const CHECK_ACTIVITY_CHANNEL = "mnemo2://check-activity";

/** The channel streaming per-worker deletion progress. */
export const DELETION_EVENT_CHANNEL = "mnemo2://worker-deletion";

/** Which phase of a deletion flow a streamed update belongs to. */
export type WorkerDeletionPhase = "checking" | "deleting";

/**
 * One streamed per-worker update of a deletion flow
 * (`mnemo2://worker-deletion`), emitted the moment it is known so the
 * open sheet can fill its rows in.
 */
export interface WorkerDeletionProgress {
  phase: WorkerDeletionPhase;
  worker_id: string;
  name: string;
  /** The worker's finished preview; null in the deleting phase. */
  preview: WorkerDeletionPreview | null;
  /** Why this worker's deletion failed; null when it was deleted. */
  error: string | null;
}
export interface TeamTransportBindings {
  invoke: typeof invoke;
  listen: typeof listen;
}

/** The frontend's typed view of the native team commands. */
export interface TeamTransport {
  /**
   * The team state. `knownTranscripts` maps each worker id to the transcript
   * revision the window already holds: those transcripts come back empty and
   * are named in `omitted_transcripts`.
   */
  snapshot(knownTranscripts?: Record<string, number>): Promise<TeamSnapshot>;
  dispatch(
    brief: string,
    planId: string,
    /** 1-based board step. */
    step: number,
    model?: string | null,
    workerId?: string | null,
    reasoningEffort?: string | null,
  ): Promise<TeamWorkerRecord>;
  message(workerId: string, text: string): Promise<TeamWorkerRecord>;
  pause(workerId: string): Promise<TeamWorkerRecord>;
  interrupt(workerId: string): Promise<TeamWorkerRecord>;
  stop(workerId: string): Promise<TeamWorkerRecord>;
  resume(workerId: string): Promise<TeamWorkerRecord>;
  /** Move a worker to another model (null effort = the model's default). */
  setModel(workerId: string, model: string, reasoningEffort: string | null): Promise<TeamWorkerRecord>;
  compact(workerId: string): Promise<TeamWorkerRecord>;
  review(
    workerId: string,
    summary: string,
    findings: TeamFinding[],
    evidence: TeamReviewEvidence,
  ): Promise<TeamWorkerRecord>;
  recordCheck(
    workerId: string,
    name: string,
    status: "passed" | "failed",
    detail?: string | null,
  ): Promise<TeamWorkerRecord>;
  resolveFinding(
    workerId: string,
    findingId: string,
    status: "fixed" | "wontfix",
    evidence?: string | null,
    justification?: string | null,
  ): Promise<TeamWorkerRecord>;
  reviewFix(
    workerId: string,
    findingId: string,
    path: string,
    oldString: string,
    newString: string,
  ): Promise<TeamWorkerRecord>;
  routeFix(workerId: string, findingId: string): Promise<TeamWorkerRecord>;
  merge(workerId: string): Promise<TeamWorkerRecord>;
  revertMerge(workerId: string): Promise<TeamWorkerRecord>;
  stopAll(): Promise<void>;
  setSlots(slots: number): Promise<TeamSnapshot>;
  /** How many finished worker sessions the project keeps (0–100); the host prunes on change. */
  setFinishedKept(finishedKept: number): Promise<TeamSnapshot>;
  deletePreview(workerIds: string[]): Promise<WorkerDeletionPreview[]>;
  deleteWorkers(workerIds: string[], discardWork: boolean): Promise<TeamDeleteOutcome>;
  messages(): Promise<TeamMessage[]>;
  onEvent(handler: (event: TeamEvent) => void): Promise<UnlistenFn>;
  /**
   * The host saved the worker ledger (no payload): some worker record changed,
   * maybe one no team event describes (a Claude Code agent worker). Optional so
   * hosts and mocks predating the channel keep working.
   */
  onChanged?(handler: () => void): Promise<UnlistenFn>;
  /**
   * Streamed per-worker deletion progress; optional so hosts and mocks
   * predating the channel keep working (rows then fill in when the
   * preview result resolves).
   */
  onDeletionEvent?(handler: (event: WorkerDeletionProgress) => void): Promise<UnlistenFn>;
  /**
   * The machine's check activity each time it changes (coalesced while output
   * streams); optional so hosts and mocks predating the channel keep working.
   */
  onCheckActivity?(handler: (activity: TeamCheckActivity) => void): Promise<UnlistenFn>;
}

/** Build the native team transport from real Tauri bindings. */
export function createTauriTeamTransport(
  bindings: TeamTransportBindings,
): TeamTransport {
  return {
    snapshot: (knownTranscripts) =>
      bindings.invoke<TeamSnapshot>("team_snapshot", {
        knownTranscripts: knownTranscripts ?? null,
      }),
    dispatch: (brief, planId, step, model, workerId, reasoningEffort) =>
      bindings.invoke<TeamWorkerRecord>("team_dispatch", {
        brief,
        planId,
        step,
        model: model ?? null,
        reasoningEffort: reasoningEffort ?? null,
        workerId: workerId ?? null,
      }),
    message: (workerId, text) =>
      bindings.invoke<TeamWorkerRecord>("team_message", { workerId, text }),
    pause: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_pause", { workerId }),
    interrupt: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_interrupt", { workerId }),
    stop: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_stop", { workerId }),
    resume: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_resume", { workerId }),
    setModel: (workerId, model, reasoningEffort) =>
      bindings.invoke<TeamWorkerRecord>("team_set_model", { workerId, model, reasoningEffort }),
    compact: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_compact", { workerId }),
    review: (workerId, summary, findings, evidence) =>
      bindings.invoke<TeamWorkerRecord>("team_review", {
        workerId,
        summary,
        findings,
        evidence,
      }),
    recordCheck: (workerId, name, status, detail) =>
      bindings.invoke<TeamWorkerRecord>("team_record_check", {
        workerId,
        name,
        status,
        detail: detail ?? null,
      }),
    resolveFinding: (workerId, findingId, status, evidence, justification) =>
      bindings.invoke<TeamWorkerRecord>("team_resolve_finding", {
        workerId,
        findingId,
        status,
        evidence: evidence ?? null,
        justification: justification ?? null,
      }),
    reviewFix: (workerId, findingId, path, oldString, newString) =>
      bindings.invoke<TeamWorkerRecord>("team_review_fix", {
        workerId,
        findingId,
        path,
        oldString,
        newString,
      }),
    routeFix: (workerId, findingId) =>
      bindings.invoke<TeamWorkerRecord>("team_route_fix", { workerId, findingId }),
    merge: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_merge", { workerId }),
    revertMerge: (workerId) =>
      bindings.invoke<TeamWorkerRecord>("team_revert_merge", { workerId }),
    stopAll: () => bindings.invoke<void>("team_stop_all"),
    setSlots: (slots) => bindings.invoke<TeamSnapshot>("team_set_slots", { slots }),
    setFinishedKept: (finishedKept) =>
      bindings.invoke<TeamSnapshot>("team_set_finished_kept", { finishedKept }),
    deletePreview: (workerIds) =>
      bindings.invoke<WorkerDeletionPreview[]>("team_delete_preview", { workerIds }),
    deleteWorkers: (workerIds, discardWork) =>
      bindings.invoke<TeamDeleteOutcome>("team_delete", { workerIds, discardWork }),
    messages: () => bindings.invoke<TeamMessage[]>("team_messages"),
    onEvent: (handler) =>
      bindings.listen<TeamEvent>(TEAM_EVENT_CHANNEL, (event) =>
        handler(event.payload),
      ),
    onChanged: (handler) =>
      bindings.listen<null>(TEAM_CHANGED_CHANNEL, () => handler()),
    onDeletionEvent: (handler) =>
      bindings.listen<WorkerDeletionProgress>(DELETION_EVENT_CHANNEL, (event) =>
        handler(event.payload),
      ),
    onCheckActivity: (handler) =>
      bindings.listen<TeamCheckActivity>(CHECK_ACTIVITY_CHANNEL, (event) =>
        handler(event.payload),
      ),
  };
}

/**
 * Create the native team transport, or `null` in a browser-only Vite session.
 * Tests may pass explicit bindings.
 */
export function createTeamTransport(
  bindings?: TeamTransportBindings,
): TeamTransport | null {
  if (!bindings && !isTauriRuntime()) return null;
  return createTauriTeamTransport(bindings ?? { invoke, listen });
}
