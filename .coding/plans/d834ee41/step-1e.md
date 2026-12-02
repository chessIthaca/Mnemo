**S5 — Frontend chips: "Hint: high 0.86", with no Laya and no nudge chip (plan d834ee41 step 1, part 5 of 5)**

Tool rule: use Mnemo's search / search_read to find code, graph_context and graph_impact before deleting or renaming any symbol (fix every caller in this sub-step), and memory_search for earlier decisions. Fall back to grep only for exact-string checks.

Intent: The worker row's routing chip reads the renamed `hint_tier` wire field and says "Hint: <tier> <share>". The "Laya unsure" chip and the "Laya suggests ... stuck" nudge chip go away. This needs S2 merged, which made the backend send `hint_tier`.

Tools: use Mnemo's tools before Grep, Glob or Bash grep. Use `search` (literal) for `laya_tier`, `nudgeChipText` and `routingChipText` in mnemo2/src, and `memory_search` for earlier decisions. Fall back to Grep only for exact-string checks.

Files and edits:
1. mnemo2/src/lib/types.ts, `WorkerRouting` (about 394-413):
   - Rename `laya_tier: string | null` to `hint_tier: string | null`, with the doc "The tier the routing hint (kNN over past outcomes) voted for, when it voted."
   - `confidence` doc: "The hint's share (0-1)."
   - `cleared` doc: "Whether the hint cleared the share gate."
   - `routed_by` doc: "Who selected the running tier: `lead`, `knn`, `lead_override` or `fallback`; old records may say `laya`."
   - Interface doc: drop "Laya".
2. mnemo2/src/lib/workerRouting.ts: delete `FINISHED`, `nudgeChipText` and the `WorkerStatus` import. Replace `routingChipText`:
   ```ts
   /**
    * The routing chip's text, or `null` when the dispatch recorded no decision:
    * - a cleared routing hint reads `Hint: high 0.86` (tier and share);
    * - a fallback reads `fallback routine`;
    * - otherwise `lead chose high` (the lead's tier, else the tier that ran);
    * - no tier at all: no chip.
    */
   export function routingChipText(routing: WorkerRouting | null | undefined): string | null {
     if (!routing) return null;
     if (routing.cleared && routing.hint_tier !== null) {
       const share = routing.confidence === null ? "" : ` ${routing.confidence.toFixed(2)}`;
       return `Hint: ${routing.hint_tier}${share}`;
     }
     const chosen = routing.lead_tier ?? routing.ran_tier;
     if (chosen === null) return null;
     return routing.routed_by === "fallback" ? `fallback ${chosen}` : `lead chose ${chosen}`;
   }
   ```
   Update the file doc so it describes one chip and does not mention Laya.
3. mnemo2/src/lib/workerRouting.test.ts: delete the `nudgeChipText` describe block and import. The fixture uses `hint_tier: "routine"` and `routed_by: "knn"`. Tests:
   - "reads the cleared hint with its share" → `Hint: routine 0.62`
   - "drops the share when none was recorded" → `Hint: routine`
   - "names the lead's tier when the hint did not clear" (`cleared: false`, `hint_tier: "high"`, `lead_tier: "high"`, `routed_by: "lead"`) → `lead chose high`
   - "names a fallback" (`cleared: false`, `hint_tier: null`, `lead_tier: "routine"`, `routed_by: "fallback"`) → `fallback routine`
   - "falls back to the tier that ran, then to no chip" → `lead chose trivial`, then `null`
   - "renders nothing without a decision" (null and undefined) → null
4. mnemo2/src/components/WorkerRow.svelte:
   - Line 9: `import { routingChipText } from "../lib/workerRouting";`.
   - Delete lines 33-34 (the nudge chip comment and `$derived`).
   - Lines 55-56 become `{#if routingChip}<span class="worker-route"><span class="route-chip" data-kind="routing">{routingChip}</span></span>{/if}`.
   - Delete the CSS rule `.route-chip[data-kind="nudge"] {...}` at line 119.
5. mnemo2/src/components/WorkerRow.test.ts (about 221-275):
   - Rename "shows the dispatch routing chip and the live nudge chip" to "shows the routing hint chip and no nudge chip".
     - routing: `{ hint_tier: "routine", confidence: 0.62, cleared: true, lead_tier: null, routed_by: "knn", ran_tier: "routine", nudged: "high" }`.
     - Expect `getByText("Hint: routine 0.62")`, `queryByText(/suggests/)` null, and exactly 1 `.route-chip`.
     - Keep the `.worker-name`/`.worker-route`/model-badge asserts.
   - Rename "clears the nudge chip once the worker finished, keeping the routing chip" to "shows the lead's tier when the hint did not clear".
     - routing with `cleared: false`, `hint_tier: "high"`, `lead_tier: "routine"`, `routed_by: "lead"`, `nudged: null`.
     - Expect "lead chose routine" and 1 chip, with the same layout asserts.
   - "renders no route line when the dispatch recorded no routing" is unchanged.

Rules: the chip text never contains "Laya". The `nudged` field stays in the type, because the backend still sends it, but nothing renders it.

Traps:
- After the edit, `laya_tier` must not appear anywhere in mnemo2/src. The search should find nothing; preview seeds belong to step 2, so if one appears, report it instead of editing it.
- svelte-check fails on type errors from a stale `laya_tier` reference.
- Do not touch TiersPage, the settings or the layaSettings files (step 2).

Done:
- [ ] In mnemo2/: `npx vitest run src/lib/workerRouting.test.ts src/components/WorkerRow.test.ts` passes.
- [ ] `npm test` is green.
- [ ] `npm run check` reports 0 errors and 0 warnings.
- [ ] A literal search for `laya_tier` and `Laya suggests` in mnemo2/src finds nothing.

Don't touch: all Rust files, TiersPage.svelte, SettingsDialog.svelte, lib/layaSettings.ts, lib/routingSettings.ts, test/preview*.ts, LayaLearningsSheet.svelte.
