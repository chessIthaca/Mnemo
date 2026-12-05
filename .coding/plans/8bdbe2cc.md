# Plan: Show agent workers' screenshots in Mission Control's worker chat

## Goal
An image a Claude Code agent worker received in a tool result (screenshot via an MCP tool, or Read of an image file) renders inline in that worker's chat in Mission Control, through the existing ToolImages/lightbox path.

## Kind
bug_fixing

## Context
WHY: agent workers (Claude Code subagents launched by the lead) have no Mnemo session; Mission Control shows their thread by converting their JSONL transcript (`~/.claude/projects/<proj>/<session>/subagents/agent-<id>.jsonl`) in `src-tauri/src/mnemo2/team/agent_log.rs::convert`, served via `team.rs` (~line 2194, `agent_log::agent_transcript`).

ROOT CAUSE (verified on real transcripts, e.g. FactoryGame agent-a1ba93525268aeae1.jsonl): a screenshot reaches the transcript as a `tool_result` whose `content` is an array holding `{"type":"image","source":{"type":"base64","media_type":"image/jpeg"|"image/png","data":"..."}}` blocks (Read on a PNG produces exactly this; MCP screenshot tools like mcp__Claude_Browser__computer screenshot / mcp__computer-use__screenshot do too, sometimes with text blocks alongside). `result_text` keeps only `text` blocks, so the image is dropped and the card shows nothing. Frontend `mnemo2/src/lib/toolImages.ts::toolImagePaths` also only finds images for `image_*` / `*_screenshot` tools by path, and `workbench_tool_image` (src-tauri/src/mnemo2/ipc.rs ~1527 -> workbench.rs `worker_tool_image`/`read_tool_image`) only reads files inside the worker checkout; agent images often live in a scratchpad outside it, or in no file at all. The per-worker folders `.coding/mnemo2/screenshots/<worker_id>/` are the merge-time archive of Mnemo workers' `.coding/browser/screenshots` and are not involved.

DECISIONS:
- Do NOT put base64 into the converted transcript (it is served in snapshots repeatedly). Instead the converted tool-result Message carries a reference per image: `MessageContent::Parts` with the result text as a `ContentPart::Text` and one `ContentPart::ImageUrl { image_url: ImageUrl { url } }` per image block, url = `agent-image:<tool_use_id>/<n>` (n = 0-based index among image blocks of that tool_result). A result with no image keeps the plain text form (existing tests unchanged). Text stays clipped as today.
- Frontend: `mnemo2/src/lib/workerThread.ts` (where a `role: "tool"` message becomes the tool entry's `result`, ~line 102-110) collects `image_url.url` strings starting with `agent-image:` from array content and exposes them so `toolImagePaths` returns them for ANY tool name when the result is successful (e.g. `result.data = { images: [...] }`, and toolImagePaths returns `data.images` string entries; existing rules kept). ToolActivity -> ToolImages -> loadToolImage(transport, workerId, path) then loads them with the same cache and lightbox.
- Backend: `workbench_tool_image` with `worker_id = Some(..)` and a `path` starting with `agent-image:` resolves the worker's agent transcript (same confined lookup as `agent_transcript`: `find_transcript` with the worker's `claude_agent_id`/`claude_agent_transcript`, confined to ~/.claude/projects), finds the `tool_result` with that `tool_use_id`, takes the n-th image block and returns `data:<media_type>;base64,<data>`. Reject a malformed reference, unknown id/index, non-base64 source, or a media_type other than image/png|jpeg|gif|webp with an error string. Read the raw file (not the 4000-char clipped conversion). Add a pure helper in agent_log.rs (e.g. `pub(super) fn agent_image(jsonl: &str, tool_use_id: &str, index: usize) -> Result<String, String>`) and a team-level accessor that ipc.rs calls.
- A lead request (worker_id None) for an agent-image: ref is an error.

CONSTRAINTS: Mnemo2 cargo commands need `--features mnemo2`. Run npm/npx via Bash.

REGRESSION TEST: `agent_image_blocks_become_image_references` in src-tauri/src/mnemo2/team/agent_log.rs tests: a transcript whose tool_result holds an image block (and one with text+image) converts to a tool message whose content parts include `agent-image:<id>/0`; without the fix the content is empty text and the test fails.

VERIFY: cargo test --features mnemo2 for agent_log and the new tests; in mnemo2: npx vitest run for toolImages and workerThread tests; svelte-check / npm run check; cargo clippy --features mnemo2.

## Acceptance scenarios
- An agent transcript line `{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t9","content":[{"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}}]}]}}` converts to a tool message whose content carries `agent-image:t9/0` and no base64.
- workbench_tool_image(worker_id=<agent worker>, path='agent-image:t9/0') returns `data:image/png;base64,iVBORw0KGgo=`; an unknown id or index returns an error.
- In Mission Control, a Read of a .png (or a screenshot tool call) by an agent worker shows the image inline in its tool card and opens in the lightbox on click.

## Steps
- [x] 1. **Map agent image blocks to references and serve them** - Files: src-tauri/src/mnemo2/team/agent_log.rs, src-tauri/src/mnemo2/team.rs (a small read-only accessor only, e.g. `agent_image(worker_id, reference)`), src-tauri/src/mnemo2/ipc.rs (`workbench_tool_image` branch for `agent-image:`), mnemo2/src/lib/workerThread.ts, mnemo2/src/lib/toolImages.ts, plus their tests (agent_log.rs tests module, mnemo2/src/lib/toolImages.test.ts, the workerThread test file). As the plan context decides: convert() emits Parts with Text + ImageUrl(`agent-image:<tool_use_id>/<n>`) for tool_results carrying image blocks; a pure `agent_image(jsonl, id, index)` returns a data URL; the ipc command routes `agent-image:` refs for agent workers to it; the frontend carries refs into the tool entry and toolImagePaths returns them for any tool. Tests by name: `agent_image_blocks_become_image_references` (regression, agent_log.rs), `agent_image_returns_the_data_url_of_the_nth_image` and `agent_image_rejects_unknown_or_malformed_references` (agent_log.rs), vitest cases that a stored tool message with an `agent-image:` image_url part yields that path from toolImagePaths for a `Read` tool and an `mcp__x__screenshot` tool, and that an unsuccessful result yields none. Done: all listed tests pass, existing agent_log/workerThread/toolImages tests pass unchanged, svelte-check and clippy clean, one commit. Do not touch workbench.rs file path confinement, ToolImages.svelte styling, or Mnemo-worker screenshot archiving.

## Bug
A screenshot a Claude Code agent worker takes (Read of a .png, or an MCP screenshot tool) shows in the worker's team chat as a tool card with an empty result and no image; Mnemo's own workers' screenshots render inline.

## Regression test
agent_image_blocks_become_image_references

## Decisions
- 2026-12-01: no spec impact: Display-only: team.rs gains a read-only accessor for agent transcript images; no routing, dispatch or external-lead behavior changes.

## Progress
- 2026-12-01 step 1 done: step 1 merged: agentShots01 (agentShots01) on claude-code/opus, merge commit 44aa53b7; review: Re-review at 6c3f28f8: imageName now shows "image <n+1>" for agent refs with a test; the rest unchanged from the full review of b88d5c49.
- 2026-12-01: Step 1 merged at 44aa53b7 (worker agentShots01, tips b88d5c49 + 6c3f28f8). Worker checks 4/4 passed. Next: lead checks, rebuild.
