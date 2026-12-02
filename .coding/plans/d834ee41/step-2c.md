**Step 2c: delete lib/layaSettings.ts and the Laya preview seed; the settings-tiers preview scene uses the routing transport**

INTENT
Nothing in the shipped app imports `lib/layaSettings.ts` any more (sub-step 2b moved TiersPage and SettingsDialog to `lib/routingSettings.ts`). Delete it, its test, and the dev-only `test/previewLaya.ts`; add a small `test/previewRouting.ts` seed so the `settings-tiers` preview scene shows the Routing hint block in a plain browser; fix the comments that point at the deleted file. Afterwards no frontend file names `laya_status`, `laya_setup`, `laya_disable`, `save_laya_settings`, `save_laya_hosted`, `laya_test_hosted`, `laya_check_start` or the `mnemo2://laya-event` channel. Those Rust commands still exist; the frontend just stops calling them.

FILES
1. DELETE `mnemo2/src/lib/layaSettings.ts`
2. DELETE `mnemo2/src/lib/layaSettings.test.ts`
3. DELETE `mnemo2/src/test/previewLaya.ts`
4. NEW `mnemo2/src/test/previewRouting.ts`
5. EDIT `mnemo2/src/test/previewScenes.ts`
6. Comment-only edits: `mnemo2/src/lib/safetySettings.ts:201`, `mnemo2/src/lib/specsSettings.ts:373`, `mnemo2/src/lib/store/settingsReload.ts:7-12`

PRECONDITION: run `git grep -n "layaSettings\|previewLaya\|seedPreviewLaya" -- mnemo2/src`. The only hits must be the files listed above. If TiersPage.svelte or SettingsDialog.svelte (or their tests) still reference layaSettings, sub-step 2b is not done: stop and report.

4) `test/previewRouting.ts` (modelled on test/previewSafety.ts; it lives under src/test, so `npm run check:no-mock` keeps passing). Write exactly:
```ts
/**
 * Dev-only seed for the `settings-tiers` preview scene: an in-memory routing
 * transport, so the Tiers page's Routing hint block loads and its Show/Hide
 * cards visibly save in a plain browser (no Tauri host).
 */
import {
  setPreviewRoutingTransport,
  type RoutingModeName,
  type RoutingStatusWire,
  type RoutingTransport,
  type TiersTopControl,
} from "../lib/routingSettings";

/** The control the scene opens on: the hint shown, 42 finished steps learned. */
const CONTROL: TiersTopControl = { choice: "suggest", knn_rows: 42, knn_min_rows: 30 };

/** An in-memory transport: the saved mode lives in this closure. */
export function createPreviewRoutingTransport(): RoutingTransport {
  let control = structuredClone(CONTROL);
  const routing = (): RoutingStatusWire => ({
    settings: { mode: control.choice, knn_min_share: 0.8, knn_min_rows: 30, fallback_tier: "high" },
  });
  return {
    topControl: async () => structuredClone(control),
    saveTopControl: async (choice: RoutingModeName) => {
      control = { ...control, choice };
      return structuredClone(control);
    },
    routingStatus: async () => routing(),
  };
}

/** Wire the preview transport for the `settings-tiers` scene; returns the restore. */
export function seedPreviewRouting(): () => void {
  setPreviewRoutingTransport(createPreviewRoutingTransport());
  return () => setPreviewRoutingTransport(null);
}
```

5) `test/previewScenes.ts` (verified lines)
- Line 22: `import { seedPreviewLaya } from "./previewLaya";` -> `import { seedPreviewRouting } from "./previewRouting";`
- Line 2523, the `settings-tiers` scene `description` -> `"The settings dialog's Tiers page: the routing hint block (how many finished steps the hint has learned from, Show or Hide hints, and the fallback tier), the five-rung ladder editor with fold hints, and what the lead sees."`
- Line 2529 `const restoreLaya = seedPreviewLaya();` -> `const restoreRouting = seedPreviewRouting();`; line 2537 `restoreLaya();` -> `restoreRouting();`.
- Line 2547 (a comment in the `settings-safety` scene): `// Same mount pattern as settings-laya;` -> `// Same mount pattern as settings-tiers;`.
- Do not change scene names or their order: `src/preview/previewScenes.test.ts` pins the list ("settings-tiers" stays).
Afterwards `git grep -in laya -- mnemo2/src/test` prints nothing.

6) Comments (no code change)
- `lib/safetySettings.ts:201` and `lib/specsSettings.ts:373`: `(mirrors lib/layaSettings.ts)` -> `(mirrors lib/routingSettings.ts)`; keep the `// ── ... ──` rule roughly the same length.
- `lib/store/settingsReload.ts:7-12`: drop the parenthesis "(plus the Laya restart sentence when a hand edit touched `[general.laya]`)", so the comment reads: show one host notice as the window's toast: the fixed "reloaded" text after a successful live reload, or the file name and parse error of a rejected one.

TESTS
No new tests. Deleting `lib/layaSettings.test.ts` removes its 9 tests, which covered only the removed Laya transport and wording; the routing parts are covered by `lib/routingSettings.test.ts` (sub-step 2a). Do not edit `src/preview/previewScenes.test.ts` (the settings-tiers scene is listed there by name only, never mounted).

TRAPS
- `verbatimModuleSyntax`: put `type` on type-only import specifiers.
- `TiersTopControl` excess-property check: the CONTROL literal has exactly `choice, knn_rows, knn_min_rows`.
- The Rust test `every_frontend_invoke_string_is_a_registered_command` also asserts that at least 100 distinct frontend invoke strings exist; dropping the 7 Laya ones leaves about 150, so it still passes.

DONE CHECKLIST (from D:\repos\Mnemo)
- `npm test --workspace mnemo2` green.
- `npm run check --workspace mnemo2` 0 errors.
- `npm run check:no-mock --workspace mnemo2` passes.
- `git grep -n "laya_status\|laya_setup\|laya_disable\|save_laya_settings\|save_laya_hosted\|laya_test_hosted\|laya_check_start\|laya-event\|layaSettings" -- mnemo2/src` prints nothing.
- `cargo test --manifest-path src-tauri/Cargo.toml -p mnemo-app --features mnemo2 --lib every_frontend_invoke_string_is_a_registered_command` passes. WITHOUT `--features mnemo2` the test module is not compiled and the run "passes" with 0 tests; the output must say `1 passed`.

DON'T TOUCH
Rust files; lib/types.ts, lib/workerRouting.ts, components/WorkerRow.svelte (step 1); TiersPage/SettingsDialog and their tests (done in 2b); lib/routingSettings.ts; indexingEngine/IndexingStatus and LayaLearningsSheet (sub-step 2d); src/preview/previewScenes.test.ts.
