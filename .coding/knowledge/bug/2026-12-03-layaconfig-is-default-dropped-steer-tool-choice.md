+++
title = "LayaConfig::is_default dropped steer_tool_choice (obsolete: LayaConfig removed)"
supersedes = "2027-01-11-layaconfig-is-default-omitted-steer-tool-choice"
created = "2026-12-03"
evidence = "src/config/general.rs has no LayaConfig."
+++

Obsolete. LayaConfig and the whole [general.laya] table are removed. An old table is ignored on load and dropped on the next save (src/config/general.rs test old_laya_and_routing_tables_are_ignored_and_dropped_on_save).
