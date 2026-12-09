## Interfaces

- 2026-12-07: Step 1 owns src/app/history_db.rs and exports exactly HistoryDb::load / describe / query plus HISTORY_ROW_CAP, HISTORY_CELL_CAP and HISTORY_QUERY_TIMEOUT; step 2 only calls them. Step 2 is dispatched after step 1 merges.
