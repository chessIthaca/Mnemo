+++
title = "history_query is SQLite rebuilt in memory from the log files, cached 30 s, not a stored database"
created = "2026-12-07"
evidence = "tests history_db_loads_every_table, history_query_reuses_the_loaded_history; timing run on D:\\repos\\Mnemo 2026-12-07"
+++

The lead's history_query (src/app/history_db.rs, wired in src-tauri/src/mnemo2/team/lead_tools.rs) builds an in-memory SQLite database from trace-index.jsonl, dispatch_routing.jsonl, reviews/findings.jsonl, team.json, plans/board.json and backlog.jsonl. It is reused for 30 s while those six files' (len, mtime) are unchanged. Why: the logs stay the single source of truth, and a stored DB would drift. Measured 2026-12-07 (7,555 trace rows): parsing ~47 ms, loading ~41 ms, a grouping query ~2 ms. SQL execution is not the bottleneck, model round trips are, so describe-first (call without sql) matters more than the engine. DuckDB was rejected: a heavy dependency for no gain at this size. Workers do not get the tool yet.
