+++
title = "Agent workers' tool-result images show via agent-image: references"
created = "2026-12-01"
evidence = "src-tauri/src/mnemo2/team/agent_log.rs tests agent_image_*; mnemo2/src/lib/toolImages.ts"
+++

Claude Code agent workers' tool_result image blocks (Read of a PNG, MCP screenshot tools) are not copied into Mission Control's snapshot. agent_log.rs::convert emits MessageContent::Parts: the text, plus ImageUrl `agent-image:<tool_use_id>/<n>` per image. workerThread.ts agentImageRefs puts them into result.data.images, and toolImagePaths returns them for any tool. workbench_tool_image routes the `agent-image:` prefix (worker only) to TeamRuntime::agent_image → agent_log::worker_agent_image, which reads the confined transcript in full and returns a data: URL (png/jpeg/gif/webp only). imageName shows such a ref as "image <n+1>".
