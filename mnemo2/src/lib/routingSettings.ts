import { invoke } from "@tauri-apps/api/core";
import { isTauriRuntime } from "./runtime";

/**
 * The routing hint on Settings > Tiers: the transport to
 * `tiers_top_control_status` / `save_tiers_top_control` /
 * `routing_settings_status` (src-tauri), and the pure helpers that map the
 * saved `[routing]` mode onto the page's Show/Hide control.
 * Wire fields are snake_case (serde), like every settings DTO in this app.
 */

/** One mnemo2.toml `[routing]` mode. All four stay valid for config
 * compatibility; only `off` vs. any other value matters now: `off` hides the
 * routing hint, every other mode shows it. */
export type RoutingModeName = "off" | "shadow" | "suggest" | "auto";

/**
 * The Tiers top-control wire (`tiers_top_control_status`,
 * `save_tiers_top_control`). Older hosts may also send retired top-control
 * fields; the page never reads them, so they are not typed here.
 */
export interface TiersTopControl {
  /** The saved `[routing]` mode. */
  choice: RoutingModeName;
  /** Finished, labelled steps the hint has learned from (0 with no team open). */
  knn_rows: number;
  /** The labelled-step count the hint starts answering at (`knn_min_rows`). */
  knn_min_rows: number;
}

/** The `[routing]` fields the page reads. */
export interface DispatchRoutingSettings {
  mode: RoutingModeName;
  knn_min_share: number;
  knn_min_rows: number;
  fallback_tier: string;
}

/** `routing_settings_status`: only `settings` is read (the host also sends a summary). */
export interface RoutingStatusWire {
  settings: DispatchRoutingSettings;
}

/** The two answers of the hint control. */
export type HintChoice = "show" | "hide";

/** The control's two cards, in display order. */
export const HINT_CHOICES: readonly { choice: HintChoice; title: string; blurb: string }[] = [
  {
    choice: "show",
    title: "Show hints",
    blurb: "When similar finished steps clearly needed another tier, the dispatch result says so. The lead's tier still runs.",
  },
  {
    choice: "hide",
    title: "Hide hints",
    blurb: "No hint line. Mnemo still learns from every finished step.",
  },
];

/** Whether a saved mode shows the hint: every mode but `off`. */
export function hintShown(mode: RoutingModeName): boolean {
  return mode !== "off";
}

/** The card a saved mode selects: `off` is Hide; `shadow`, `suggest` and `auto` are Show. */
export function hintChoiceOf(mode: RoutingModeName): HintChoice {
  return hintShown(mode) ? "show" : "hide";
}

/**
 * The mode to save for a card pick, or `null` when nothing must be written.
 * Hide writes `off`. Show writes `suggest` only when the saved mode is `off`;
 * a saved `shadow`, `suggest` or `auto` already shows the hint and is kept
 * exactly as it is (never rewritten).
 */
export function modeForHintChoice(choice: HintChoice, current: RoutingModeName): RoutingModeName | null {
  if (choice === "hide") return current === "off" ? null : "off";
  return current === "off" ? "suggest" : null;
}

/** The block's learned line. */
export function learnedText(control: TiersTopControl): string {
  return `Learned from ${control.knn_rows} finished steps; hints start at ${control.knn_min_rows}.`;
}

/** What tier `auto` runs on when no hint clears. */
export function fallbackText(settings: DispatchRoutingSettings): string {
  return `Tier auto without a clear hint runs on ${settings.fallback_tier}.`;
}

/** Every Tauri command this module may invoke. */
export const ROUTING_COMMANDS = [
  "tiers_top_control_status",
  "save_tiers_top_control",
  "routing_settings_status",
] as const;

/** The Tauri API surface the transport needs, injected for tests and previews. */
export interface RoutingTransportBindings {
  invoke: typeof invoke;
}

/** The IPC surface the Tiers page needs. */
export interface RoutingTransport {
  topControl(): Promise<TiersTopControl>;
  saveTopControl(choice: RoutingModeName): Promise<TiersTopControl>;
  routingStatus(): Promise<RoutingStatusWire>;
}

/** The real IPC transport over the Tauri bindings. */
export function createTauriRoutingTransport(bindings: RoutingTransportBindings): RoutingTransport {
  return {
    topControl: () => bindings.invoke<TiersTopControl>("tiers_top_control_status"),
    saveTopControl: (choice) => bindings.invoke<TiersTopControl>("save_tiers_top_control", { choice }),
    routingStatus: () => bindings.invoke<RoutingStatusWire>("routing_settings_status"),
  };
}

// ── Preview seam (mirrors lib/safetySettings.ts) ─────────────────────────────

let previewRoutingTransport: RoutingTransport | null = null;

/** Install the preview transport (dev-only; no Tauri host in a browser). */
export function setPreviewRoutingTransport(transport: RoutingTransport | null): void {
  previewRoutingTransport = transport;
}

/** The Tiers page's transport: the preview one when seeded, the Tauri one in
 * the desktop app, null in a plain browser. */
export function createRoutingTransport(bindings?: RoutingTransportBindings): RoutingTransport | null {
  if (previewRoutingTransport) return previewRoutingTransport;
  if (!isTauriRuntime()) return null;
  return createTauriRoutingTransport(bindings ?? { invoke });
}
