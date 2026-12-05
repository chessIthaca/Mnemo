**Step 2b: the Tiers page shows the Routing hint block; the Settings dialog wires the routing transport**

INTENT
Rewrite Settings > Tiers so it offers nothing Laya: no "Does Laya help pick the tier?" four-way choice, no Install/Turn on/Retry/Turn off, no "Where Laya runs" (hosted URL, API key, Test, Remove key), no Laya check and its progress, no "How Laya is doing", no "Other things Laya can do" flags, no "Laya: involved" tier-card chips. In their place, at the top of the page, a small "Routing hint" block: the learned line, a two-card Show/Hide control mapped onto the saved `RoutingMode`, and the fallback line. The ladder editor and "What the lead sees" stay. The page and the dialog switch from `lib/layaSettings` to `lib/routingSettings` (created in sub-step 2a; read it first, it has every type and helper you need). Afterwards the page calls only `tiers_top_control_status`, `save_tiers_top_control` and `routing_settings_status`.

FILES
1. `mnemo2/src/components/TiersPage.svelte`
2. `mnemo2/src/lib/settingsState.ts` (delete `LAYA_LABELS`)
3. `mnemo2/src/components/SettingsDialog.svelte`
4. `mnemo2/src/components/TiersPage.test.ts`
5. `mnemo2/src/components/SettingsDialog.test.ts`
Do not edit or delete lib/layaSettings.ts, lib/layaSettings.test.ts, test/previewLaya.ts or test/previewScenes.ts here (sub-step 2c does; they keep compiling untouched).

API YOU USE (lib/routingSettings.ts, already present)
`type RoutingModeName = "off"|"shadow"|"suggest"|"auto"`; `interface TiersTopControl { choice; knn_rows; knn_min_rows; laya_status?; checkpoint? }`; `interface RoutingStatusWire { settings: { mode; knn_min_share; knn_min_rows; fallback_tier } }`; `type HintChoice = "show"|"hide"`; `HINT_CHOICES` (cards "Show hints" / "Hide hints" with blurbs); `hintShown(mode)`; `hintChoiceOf(mode)`; `modeForHintChoice(choice, current): RoutingModeName | null`; `learnedText(control)` -> "Learned from {knn_rows} finished steps; hints start at {knn_min_rows}."; `fallbackText(settings)` -> "Tier auto without a clear hint runs on {fallback_tier}."; `interface RoutingTransport { topControl(); saveTopControl(choice: RoutingModeName); routingStatus() }`; `interface RoutingTransportBindings { invoke }`; `createTauriRoutingTransport(bindings)`; `createRoutingTransport()`; `ROUTING_COMMANDS`.

1) `lib/settingsState.ts`: delete lines 3-14 (the `LAYA_LABELS` doc comment, the const, and one of the two blank lines after it). Nothing else uses it after the TiersPage edit.

2) `components/TiersPage.svelte` (current line numbers)
SCRIPT
- Imports (lines 2-27): keep `ArrowDown, ArrowUp, X` and `untrack`; DELETE line 4 (the `IndexPass` import); line 6 becomes `import { allSpecs, cloneTiers, errorText, moveItem, priceOfSpec } from "../lib/settingsState";`; REPLACE lines 7-26 (the `../lib/layaSettings` import) with
  `import { fallbackText, HINT_CHOICES, hintChoiceOf, hintShown, learnedText, modeForHintChoice, type HintChoice, type RoutingStatusWire, type RoutingTransport, type TiersTopControl } from "../lib/routingSettings";`
  Keep the `trackUnsaved` import.
- Lines 29-36 doc comment: rewrite: the page has the routing hint block, the five-rung ladder editor and the collapsed "What the lead sees"; only the ladder is saved by hand. No "Laya".
- Lines 37-52 props: remove `layaTransport` and `evalPass`; add `routingTransport: RoutingTransport | null`. Final props: `transport, routingTransport, endpoints, tiers, ontiers`.
- DELETE lines 54-358 entirely (top control, CHOICES, choice, layaHelps, shownStatus, choiceWarning, choiceDisabled, choiceUnlocked, saveChoice, pickChoice, startSetup, stopLaya, all "Where Laya runs" state and functions, refreshAll, refreshRouting, the Laya check block and its `$effect`). In their place add exactly:
  ```ts
  // ── The routing hint ────────────────────────────────────────────────────

  /** The saved mode plus the learned-step counts. */
  let topControl = $state<TiersTopControl | null>(null);
  /** The `[routing]` table (for the fallback tier). */
  let routingStatus = $state<RoutingStatusWire | null>(null);
  let loadError = $state("");
  let hintSaving = $state(false);
  let hintError = $state("");
  /** The saved mode: `off` until the first read lands. */
  const mode = $derived(topControl?.choice ?? "off");

  /** Save a card pick; a pick that keeps the saved mode writes nothing. */
  async function pickHint(choice: HintChoice): Promise<void> {
    const active = routingTransport;
    if (active === null || hintSaving) return;
    const target = modeForHintChoice(choice, mode);
    if (target === null) return;
    hintSaving = true;
    hintError = "";
    try {
      topControl = await active.saveTopControl(target);
    } catch (error) {
      hintError = errorText(error);
    } finally {
      hintSaving = false;
    }
  }
  ```
- Keep lines 360-476 (the ladder script) unchanged.
- Lines 488-494, the `dispatchPreview` doc comment: drop "(Laya is never offered escalate)"; say suggest and auto add the `auto` line.
- Lines 513-515 become (the old `choice` no longer exists; use `mode`):
  ```ts
  if (mode === "suggest" || mode === "auto") {
    lines.push("auto - pick from similar finished steps, else the fallback tier (never escalate)");
  }
  ```
- DELETE lines 519-553 (`summaryText`, `decisionsText`, the flag state and `toggleFlag`).
- Lines 555-586: replace the section header, `activeTransport` and the load `$effect` with:
  ```ts
  // ── Loading and leaving with unsaved edits ─────────────────────────────

  /** The transport the page loads with. */
  const activeTransport = $derived(routingTransport);

  /** Load the hint's two wires once per transport (the dialog keeps it open). */
  $effect(() => {
    const active = activeTransport;
    if (active === null) return;
    let cancelled = false;
    loadError = "";
    Promise.all([active.topControl(), active.routingStatus()])
      .then(([control, routing]) => {
        if (cancelled) return;
        topControl = control;
        routingStatus = routing;
      })
      .catch((error) => {
        if (!cancelled) loadError = errorText(error);
      });
    return () => {
      cancelled = true;
    };
  });
  ```
  There is no event listener any more (`onLayaEvent` is gone).
- Keep lines 588-590 (`trackUnsaved(() => ladderChanged);`); its comment becomes "Only the ladder's own edits hold the page: the hint saves on its own click."

MARKUP
- Lines 602-606: keep `{#if loadError}`; the `{:else if layaTransport === null}` branch becomes `{:else if routingTransport === null}` with the text `Routing settings are available in the desktop app.` (same `load-note` class).
- REPLACE lines 608-827 (the whole "(a) The top control" section) with this structure:
  ```svelte
  <!-- (a) The routing hint -->
  <section class="group" aria-label="Routing hint">
    <header>
      <h3>Routing hint</h3>
      <p class="micro">The lead picks each worker's tier. Mnemo compares a new step with finished ones and can say which tier similar steps needed.</p>
    </header>
    {#if topControl !== null}
      <p class="micro hint-line">{learnedText(topControl)}</p>
      <div class="choice-grid" role="radiogroup" aria-label="Show the routing hint">
        {#each HINT_CHOICES as entry (entry.choice)}
          <label class="choice-card" class:selected={hintChoiceOf(mode) === entry.choice}>
            <input
              type="radio"
              name="routing-hint"
              value={entry.choice}
              checked={hintChoiceOf(mode) === entry.choice}
              disabled={hintSaving}
              onchange={() => void pickHint(entry.choice)}
            />
            <span class="choice-title">{entry.title}</span>
            <span class="micro">{entry.blurb}</span>
          </label>
        {/each}
      </div>
      {#if hintShown(mode) && routingStatus !== null}
        <p class="micro hint-line">{fallbackText(routingStatus.settings)}</p>
      {/if}
      {#if hintError}<p class="section-error" role="alert">{hintError}</p>{/if}
    {/if}
  </section>
  ```
  The learned line is ALWAYS shown once `topControl` has loaded, whatever the mode and even when knn_rows < knn_min_rows. The fallback line shows only while the hint is shown.
- Ladder (lines 829-977): DELETE lines 844-846 (the `{#if layaHelps && LAYA_LABELS[tier.id]}` chip block). Line 849's label text becomes `Definition — what the lead reads this tier as` (it must still start with "Definition"; a kept test uses `getByLabelText(/^Definition/)`).
- Keep lines 979-986 ("What the lead sees").
- DELETE lines 988-1034 ("How Laya is doing" and "Other things Laya can do").

STYLE (lines 1038-1122)
Delete the rules whose classes are gone from the markup (svelte-check warns on unused selectors): `.readiness`, `.backend`, `.hosted-form`, `.hosted-field`, `.hosted-field input`, `.hosted-note`, `.spacer`, `.result.ok`, `.result.bad`, `.status-state`, `.status-state.ok`, `.failure-note`, `.progress`, `.progress > div`, `.check`, `.check .button`, `.laya-label`, `.lever-list`, `.lever-row`, `.lever-row input`, `.lever-text`, `.summary-list` and its three child rules, plus the `/* Where Laya runs */` and `/* The Laya check */` comments. Keep `.choice-grid`, `.choice-card*`, `.choice-title`, `.group*`, `.micro`, `.load-*`, all ladder rules, `.preview`, `.quiet-details*`, `.section-actions`, `.section-buttons`, `.section-error`, `.section-note`, `.hint`. Add `.hint-line { margin: 0; }`. Rename `/* The top control */` to `/* The routing hint */`.
After the edit, TiersPage.svelte must not contain "laya" in any casing.

3) `components/SettingsDialog.svelte`
- Line 5 `import { createLayaTransport } from "../lib/layaSettings";` -> `import { createRoutingTransport } from "../lib/routingSettings";`.
- Line 10: `app` is used only on line 297, so the import becomes `import { currentProject } from "../lib/store";`.
- Line 77: `initialPage?: Page | "laya"` -> `initialPage?: Page`.
- Lines 83-88 `startPage`: signature `startPage(requested: Page): Page`; delete the `if (requested === "laya") return "tiers";` line and the "retired Decisions page" half of its doc comment. No caller passes "laya" (verified: TopBar passes "project", LeadChat "models").
- Line 151: `const layaTransport = $derived(open ? createLayaTransport() : null);` -> `const routingTransport = $derived(open ? createRoutingTransport() : null);`.
- Line 297: `<TiersPage {transport} {routingTransport} {endpoints} {tiers} ontiers={(next) => (tiers = next)} />` (no `evalPass`).

4) `components/TiersPage.test.ts`
- Imports: drop both `../lib/layaSettings` imports (lines 5-6) and the `IndexPass` import (line 3); import `createTauriRoutingTransport, ROUTING_COMMANDS, type RoutingStatusWire, type RoutingTransport, type RoutingTransportBindings, type TiersTopControl` from `../lib/routingSettings`.
- Keep `endpoint`, `rung`, `ladder`, `makeSettings`. DELETE `status()` and `evalRecord()`. `control()` returns `{ choice: "suggest", knn_rows: 42, knn_min_rows: 30, ...overrides }` (no laya_status/checkpoint). `routingWireSnapshot(settings: Partial<RoutingStatusWire["settings"]> = {})` returns `{ settings: { mode: "suggest", knn_min_share: 0.8, knn_min_rows: 30, fallback_tier: "high", ...settings } }`.
- Replace `makeLaya` with `makeRouting(overrides: { control?: Partial<TiersTopControl>; saveRejects?: boolean } = {})` returning `{ transport, readControl }`, where `transport: RoutingTransport` has `topControl`, `routingStatus` (its `mode` follows the current control's choice) and `saveTopControl` (a `vi.fn`; throws `new Error("Routing settings unavailable")` when `saveRejects`, else stores the new choice and returns a clone of the control). No `emit`.
- `renderPage`: option `laya` -> `routing`; prop `layaTransport` -> `routingTransport`; drop `evalPass`; add an option `routingTransport?: RoutingTransport | null` that, when the key is present (including `null`), is passed instead of `routing.transport` (use `"routingTransport" in options`).
- Rewrite the file's top doc comment without Laya.
- DELETE these tests (current titles): "disables the three Laya choices when Laya is not installed and offers the install"; "offers Turn on while Laya is off, and a warning that the saved choice cannot run"; "describes the top control as Mnemo2's own and shows no Reflex switch"; "offers Retry with the failure's error after a failed start"; "shows the checkpoint and the kNN labelled-worker count when ready"; "says when Laya starts using what it has learned, while it is below that count"; "saves the picked choice once through the combined command"; "shows the Laya label chips only while Laya helps pick"; "hides 'How Laya is doing' for 'No: the lead picks' and shows it read-only when Laya helps"; "has no tuning inputs"; "shows the check's progress"; "shows a failed check as an alert"; "shows the last check and the coverage note"; "Check again calls the transport, and it is disabled while running"; "re-reads routing when a check finishes"; "a choice below its unlock count saves directly with a hint"; "a flag switch saves at once and reverts on failure"; and every test from "defaults to this computer and shows no hosted fields" (line 599) to the end of the file (hosted URL/key/Test and install-progress tests).
- KEEP, only renaming `laya: makeLaya(...)` to `routing: makeRouting(...)` where it appears: "keeps the trivial tier's last model — the remove button refuses"; "refuses to save a ladder whose trivial tier has no model"; "hints at the tier an empty tier folds down to, and notes escalate"; "offers Run as on every tier but escalate, with the agent choices in order"; "picks Opus on High: hint, preview suffix, and the saved wire"; "Discard drops the Run as pick back to Mnemo models"; "picks Opus at xhigh effort: preview suffix, and the saved wire"; "switching Run as back to Mnemo models clears the agent effort"; "offers no Agent effort while Run as is Mnemo models"; "the ladder is not dirty after a save that changes resolves_to".
- ADD inside `describe("TiersPage")` (when one test renders the page more than once, scope queries with `within(rendered.container)`):
  a. `it("shows the routing hint block with the learned-step count")`: control `{ knn_rows: 42, knn_min_rows: 30 }`; `await screen.findByText("Learned from 42 finished steps; hints start at 30.")`; `screen.getByRole("region", { name: "Routing hint" })` exists. Proves the block renders knn_rows.
  b. `it("still shows the learned line below the start count")`: control `{ knn_rows: 12, knn_min_rows: 30 }` -> "Learned from 12 finished steps; hints start at 30.".
  c. `it("shows shadow, suggest and auto as Show hints and off as Hide hints")`: for each of the four modes render, wait for the learned line, then `(getByRole("radio", { name: /^Show hints/ }) as HTMLInputElement).checked` is true for shadow/suggest/auto and false for off; the `/^Hide hints/` radio the opposite.
  d. `it("mode off hides the hint: Hide is selected and no fallback line shows")`: choice "off"; after the learned line loads, the Hide radio is checked and `queryByText(/Tier auto without a clear hint/)` is null.
  e. `it("a shown hint names the fallback tier")`: choice "auto"; `findByText("Tier auto without a clear hint runs on high.")`.
  f. `it("Hide hints saves off and Show hints saves suggest")`: from choice "suggest" click the Hide radio -> `saveTopControl` called with "off"; wait until the Hide radio is checked, click Show -> called with "suggest"; exactly 2 calls in total.
  g. `it("a failed hint save shows the error")`: `saveRejects: true`, choice "suggest", click Hide -> `findByText("Routing settings unavailable")`.
  h. `it("offers no Laya controls")`: default render; after the learned line loads: `container.textContent` does not match `/laya/i`; `queryByRole("checkbox")` null; `queryByLabelText("Hosted URL")` null; `queryByRole("button", { name: /Install|Turn on|Check again/ })` null; `queryByRole("progressbar")` null.
  i. `it("invokes only the routing commands")`: build the page's transport with `createTauriRoutingTransport({ invoke })`, where `invoke` is `vi.fn(async (command: string, payload?: Record<string, unknown>) => ...)` that records the command and answers `routing_settings_status` with `routingWireSnapshot()` and the other two with a control (for `save_tiers_top_control` use `payload.choice` as the choice), cast `as unknown as RoutingTransportBindings["invoke"]`. Render with it via the `routingTransport` option, wait for the learned line, click Hide; then every recorded command is in `ROUTING_COMMANDS` and the list contains "save_tiers_top_control". Proves the page invokes no Laya command.
  j. `it("the dispatch preview offers auto only for suggest and auto")`: for "suggest" and "auto" the container text contains "auto - pick from similar finished steps, else the fallback tier (never escalate)"; for "off" and "shadow" it does not. Wait for the learned line first (`mode` comes from the loaded wire). The `<pre>` is in the DOM even while its `<details>` is closed.
  k. `it("explains routing settings need the desktop app without a routing transport")`: `renderPage({ routingTransport: null })` -> `findByText("Routing settings are available in the desktop app.")`, and `getByRole("region", { name: "Trivial tier" })` still renders.

5) `components/SettingsDialog.test.ts`
- Line 15: `layaTransport` -> `routingTransport` in `vi.hoisted`; lines 252 and 677 (`mocks.layaTransport = null;` in both `beforeEach`) -> `mocks.routingTransport = null;`.
- Lines 34-37: mock `"../lib/routingSettings"` with `createRoutingTransport: () => mocks.routingTransport` (same `importOriginal` shape).
- Lines 181-241 `makeLayaTransport()` -> `makeRoutingTransport()` that sets and returns `mocks.routingTransport = { topControl, routingStatus, saveTopControl }` (vi.fn spies): control `{ choice: "suggest", knn_rows: 42, knn_min_rows: 30 }`, routing `{ settings: { mode: "suggest", knn_min_share: 0.8, knn_min_rows: 30, fallback_tier: "high" } }`. Keep the comment's point (the routing wire carries no `effort` key) without the word Laya.
- Test at line 580 "opens the Tiers page's other Laya features and shows the readiness line" -> `it("opens the Tiers page with the routing hint block")`: no "Decisions" button; click "Tiers"; `findByText("Learned from 42 finished steps; hints start at 30.")`; `screen.queryByText(/Laya/)` is null.
- DELETE "passes the store's laya pass to the page" (line 595) and "opens the Tiers page when asked for the retired Decisions page" (line 612).
- Line 620 test -> `it("explains routing settings need the desktop app without a routing transport")` expecting "Routing settings are available in the desktop app.".
- Lines 984-990 ("opening Tiers with no edits does not ask before leaving"): call `makeRoutingTransport()`; wait with `await screen.findByText(/Learned from 42 finished steps/)`; reword the comment without Laya.

TRAPS
- svelte-check: removing `LAYA_LABELS` fails the check if any reference remains; removing the `evalPass` prop fails it if SettingsDialog still passes it. Do both edits together.
- A radio's `onchange` fires only on a real change; clicking the already-checked card does nothing, which is correct (`modeForHintChoice` returns null for it anyway).
- `mode` derives from `topControl`; after a save `topControl` is replaced by the returned wire, so the selected card follows the saved value.
- Radio accessible names include the blurb: match `/^Show hints/` and `/^Hide hints/`, not exact strings.
- The page calls only the three `RoutingTransport` methods.
- lib/layaSettings.ts, its test, test/previewLaya.ts and test/previewScenes.ts stay as they are and still compile (nothing they import is removed). Until sub-step 2c the `settings-tiers` preview scene shows the "desktop app" note; that is expected.

DONE CHECKLIST (from D:\repos\Mnemo)
- `npm test --workspace mnemo2` green.
- `npm run check --workspace mnemo2` 0 errors, and no new warnings for TiersPage.svelte.
- `git grep -il laya -- mnemo2/src/components/TiersPage.svelte mnemo2/src/components/SettingsDialog.svelte mnemo2/src/lib/settingsState.ts` prints nothing.

DON'T TOUCH
Rust files; lib/types.ts, lib/workerRouting.ts, components/WorkerRow.svelte (step 1); lib/routingSettings.ts (read only; use what is there); lib/layaSettings.ts and its test; everything under src/test; indexingEngine/IndexingStatus; LayaLearningsSheet; App.svelte.
