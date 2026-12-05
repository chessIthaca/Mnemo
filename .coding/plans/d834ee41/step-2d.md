**Step 2d: drop the "laya" indexing pass from the status line; the learnings sheet says "routing hint"**

INTENT
The startup status line no longer knows a Laya check pass: `IndexingSnapshot` loses its optional `laya` field, `PassKind` loses `"laya"`, and `IndexingStatus.svelte` shows no "Checking Laya" / "Laya checked" / "Laya check failed" entries. The Rust host keeps sending a `laya` field until a later step; the frontend simply ignores it (no crash, nothing shown, a failed one included). Separately, the learnings sheet (which stays, with its file and component names) stops saying "Laya" to the user.

FILES
1. `mnemo2/src/lib/indexingEngine.ts`
2. `mnemo2/src/lib/indexingEngine.test.ts`
3. `mnemo2/src/components/IndexingStatus.svelte`
4. `mnemo2/src/components/IndexingStatus.test.ts`
5. `mnemo2/src/components/LayaLearningsSheet.svelte` (two strings only)
6. `mnemo2/src/components/LayaLearningsSheet.test.ts` (the two matching assertions only)
`lib/layaLearnings.ts` needs NO change: "Laya" appears there only in comments and in type/function names, and `offerMessage` (lines 79-86) already says "routing decisions". Keep the `laya_learnings_offers` / `laya_learnings_decide` invokes and the `mnemo2://laya-learnings` channel exactly as they are (those commands stay in Rust).

PRECONDITION: sub-step 2c is merged (test/previewLaya.ts, which wrote `indexing.laya`, is gone). Check with `git grep -n "\.laya\b\|laya:" -- mnemo2/src`: the only hits allowed are in files of this sub-step and in the step-1 files lib/types.ts / lib/workerRouting.ts (which you do not touch).

1) `lib/indexingEngine.ts`
- Line 8 comment -> "One startup pass: the code index, the memory reconcile, or the memory re-embed."
- Line 11 comment: drop "tasks for the Laya check, ".
- DELETE lines 27-28 (`/** The Laya routing check; absent until a check has run. */` and `laya?: IndexPass | null;`).
- Line 71 -> `export type PassKind = "code" | "memory" | "embeddings";`
- DELETE line 78 (the `snapshot?.laya` push).

2) `lib/indexingEngine.test.ts`
- Test "lists the passes in display order, the memory re-embed last" (lines 13-21): remove `laya: running(34, 207),` and expect `["code", "memory", "embeddings"]`.
- ADD `it("ignores a laya pass an older host still sends")`: `const legacy = { ...snapshot({}), laya: running(34, 207) } as IndexingSnapshot;` then `expect(runningPasses(legacy)).toEqual([])`. The `as` is needed because `laya` is no longer in the type; never put `laya` inside the `snapshot({...})` argument (excess-property error).

3) `components/IndexingStatus.svelte`
- Line 11 -> `const KINDS = ["code", "memory", "embeddings"] as const;`
- Delete the `laya:` entry in each of the five records (lines 17, 24, 31, 38, 45). `Record<Kind, string>` makes svelte-check fail if one stays.
Nothing else changes: the `failed` list iterates `KINDS`, so a failed `laya` pass from the host is no longer shown.

4) `components/IndexingStatus.test.ts`
- DELETE the four tests "shows the Laya check with its task count and a progress bar", "shows the Laya check before its total is known", "confirms the Laya check when it finishes", "names a failed Laya check" (lines 66-98).
- ADD `it("shows nothing for a laya pass an older host still sends")`: `setIndexing({ ...snapshot({}), laya: { state: "running", done: 34, total: 207, detail: null } } as IndexingSnapshot); render(IndexingStatus);` then `expect(screen.queryByRole("progressbar")).toBeNull()` and `expect(screen.queryByText(/Laya/)).toBeNull()`.
- ADD `it("shows no failure for a failed laya pass an older host still sends")`: same shape with `{ state: "failed", done: 0, total: 207, detail: "stopped" }`; `expect(screen.queryByText(/check failed/i)).toBeNull()` and `expect(screen.queryByTitle("stopped")).toBeNull()`.

5) `components/LayaLearningsSheet.svelte` lines 91-92
- `title="Update Laya's learnings?"` -> `title="Update what the routing hint has learned?"`
- `eyebrow="LAYA'S LEARNINGS"` -> `eyebrow="ROUTING HINT"`
Leave the `console.error("laya learnings: ...")` messages (developer log text, asserted by tests at lines 172 and 189, part of the kept laya_learnings internals), the component name and the imports unchanged.

6) `components/LayaLearningsSheet.test.ts` lines 49 and 153: `{ name: "Update Laya's learnings?" }` -> `{ name: "Update what the routing hint has learned?" }`. Nothing else.

TRAPS
- svelte-check strictness: object literals typed `IndexingSnapshot` / `Partial<IndexingSnapshot>` reject a `laya` key; use the spread-then-`as IndexingSnapshot` shape shown above.
- Do not touch `lib/types.ts` (step 1 owns it; it imports `IndexingSnapshot` and keeps working). `lib/store/indexing.ts` needs no change.

DONE CHECKLIST (from D:\repos\Mnemo)
- `npm test --workspace mnemo2` green.
- `npm run check --workspace mnemo2` 0 errors.
- `cargo test --manifest-path src-tauri/Cargo.toml -p mnemo-app --features mnemo2 --lib every_frontend_invoke_string_is_a_registered_command` passes with `1 passed`.
- `git grep -il laya -- mnemo2/src` lists only justified files; put this list in the commit message: App.svelte (mounts LayaLearningsSheet); components/LayaLearningsSheet.svelte and .test.ts, lib/layaLearnings.ts and .test.ts (kept laya_learnings commands, channel and dev log text); lib/toolCardPaths.ts (false positive: the word "displayable"); and, only if step 1 has not merged yet, its files lib/types.ts, lib/workerRouting.ts, lib/workerRouting.test.ts, components/WorkerRow.test.ts.

DON'T TOUCH
Rust files; lib/types.ts, lib/workerRouting.ts, components/WorkerRow.svelte (step 1); lib/layaLearnings.ts; App.svelte; TiersPage, SettingsDialog, routingSettings; everything under src/test.
