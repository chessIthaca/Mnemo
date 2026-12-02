**Step 2a: add lib/routingSettings.ts, the routing-hint transport and view helpers (add-only)**

INTENT
Create the new, Laya-free frontend module that the Tiers page will use for the "Routing hint" block. It wraps the three Tauri commands that stay (`tiers_top_control_status`, `save_tiers_top_control`, `routing_settings_status`) and holds the pure helpers that map the saved `RoutingMode` onto a two-option Show/Hide control. Nothing imports it yet; `lib/layaSettings.ts` stays untouched in this sub-step (sub-step 2c deletes it). No Rust changes.

FILES
1. NEW `mnemo2/src/lib/routingSettings.ts`
2. NEW `mnemo2/src/lib/routingSettings.test.ts`
Nothing else.

WIRE FACTS (verified in src-tauri/src/mnemo2/laya_settings.rs; do not edit Rust)
- `tiers_top_control_status` (no args) and `save_tiers_top_control` (args object `{ choice }`, choice one of "off"|"shadow"|"suggest"|"auto") both return `TiersTopControlWire`: `{ choice: string, laya_status: string, checkpoint: string|null, knn_rows: number, knn_min_rows: number }`. A later step removes `laya_status` and `checkpoint`, so the TS type marks them optional and the page never reads them.
- `routing_settings_status` (no args) returns `RoutingSettingsWire`: `{ settings: RoutingSettings, summary: RoutingLogSummary, eval: EvalRecord|null }`. The frontend only needs `settings.mode`, `settings.knn_min_share`, `settings.knn_min_rows`, `settings.fallback_tier`. `summary` and `eval` are deliberately NOT typed (a later Rust step changes them); extra wire fields are harmless at runtime.
- Do NOT add a transport method for `routing_log_summary` (nothing renders it).
- `knn_min_share` is not editable today (the page has no tuning inputs), so the page does not show or edit it.

EXACT CONTENT OF `lib/routingSettings.ts` (doc comments may be reworded but must NOT contain the word "Laya" in any casing)

```ts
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

/** The Tiers top-control wire (`tiers_top_control_status`, `save_tiers_top_control`). */
export interface TiersTopControl {
  /** The saved `[routing]` mode. */
  choice: RoutingModeName;
  /** Finished, labelled steps the hint has learned from (0 with no team open). */
  knn_rows: number;
  /** The labelled-step count the hint starts answering at (`knn_min_rows`). */
  knn_min_rows: number;
  /** Sent by older hosts only; never read. */
  laya_status?: string;
  /** Sent by older hosts only; never read. */
  checkpoint?: string | null;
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
```

RULES AND EDGE CASES
- The invoke strings must be literal string arguments of `bindings.invoke<...>("...")`: the Rust test `every_frontend_invoke_string_is_a_registered_command` scans `invoke` calls in every non-test .ts/.svelte file under mnemo2/src; all three names are registered today.
- The literal text of `learnedText` and `fallbackText` is load-bearing; later sub-steps and tests match it exactly, trailing periods included.
- `modeForHintChoice` must never return "shadow" or "auto", and returns `null` (no save) for Show on shadow/suggest/auto and for Hide on off. This is how a saved shadow or auto value survives: the page never rewrites it unless the user picks Hide.

TESTS (`lib/routingSettings.test.ts`, one `describe("routingSettings", ...)` with `beforeEach(() => setPreviewRoutingTransport(null))`)
Copy the `recordingBindings()` helper shape from `lib/layaSettings.test.ts:38-48` (records `{ command, payload }`, returns a fixed `TiersTopControl`), typed with `RoutingTransportBindings["invoke"]` and without `listen`.
1. `it("is null in a browser-only session until the preview seeds a transport")`: same as layaSettings.test.ts:53-60 with the routing functions.
2. `it("wires the top control to its two commands, sending the choice by name")`: `topControl()` then `saveTopControl("off")`; commands equal `["tiers_top_control_status", "save_tiers_top_control"]`; second payload equals `{ choice: "off" }`.
3. `it("reads the routing table through routing_settings_status")`: `routingStatus()`; commands equal `["routing_settings_status"]`, payload `{}`.
4. `it("invokes only the routing commands")`: call all three methods; every recorded command is in `ROUTING_COMMANDS`; and `ROUTING_COMMANDS` contains none of `laya_status, laya_setup, laya_disable, save_laya_settings, save_laya_hosted, laya_test_hosted, laya_check_start`.
5. `it("names no Laya command in its source")`: `import source from "./routingSettings.ts?raw";` (same pattern as lib/attachImages.test.ts:26) and `expect(source).not.toMatch(/laya/i)`. This is the grep test over the transport, and why no comment in routingSettings.ts may say "Laya".
6. `it("maps every saved mode onto the Show/Hide control")`: `hintChoiceOf` gives off->"hide", shadow/suggest/auto->"show"; `hintShown("off")` false, the other three true.
7. `it("writes off for Hide and suggest for Show only from off")`: a table over all 8 (choice, mode) pairs: hide+off->null, hide+shadow/suggest/auto->"off", show+off->"suggest", show+shadow/suggest/auto->null.
8. `it("words the learned line and the fallback line")`: `learnedText({ choice: "suggest", knn_rows: 42, knn_min_rows: 30 })` === "Learned from 42 finished steps; hints start at 30."; `fallbackText({ mode: "suggest", knn_min_share: 0.8, knn_min_rows: 30, fallback_tier: "high" })` === "Tier auto without a clear hint runs on high.". The control literal has no `laya_status`/`checkpoint` and must type-check (proves those fields are optional).

TRAPS
- `verbatimModuleSyntax` is on: type-only imports use `import type` or `type X` specifiers.
- Do not import anything from `./layaSettings`.
- Object literals typed `TiersTopControl`/`DispatchRoutingSettings` get excess-property checks: add no fields beyond the interfaces (no `nudges`, `min_words`, `summary`, `eval`).

DONE CHECKLIST (run from D:\repos\Mnemo)
- `npm test --workspace mnemo2` green.
- `npm run check --workspace mnemo2` reports 0 errors.

DON'T TOUCH
Any Rust file; mnemo2/src/lib/types.ts, lib/workerRouting.ts, components/WorkerRow.svelte (step 1); lib/layaSettings.ts and every other existing file.
