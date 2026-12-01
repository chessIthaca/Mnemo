+++
title = "Mnemo2 open-worker requests resync the team snapshot once on a missing id"
created = "2026-11-30"
evidence = "commit c8b21182 on wt/agent-openResy (plan b304f4a4 step 2); npm test --workspace mnemo2 1754 passed; both new tests fail on fc064dfe before the fix"
+++

mnemo2/src/lib/store/externalLead.ts `handleOpenWorkerRequest` is now async and resyncs before it calls a request a miss. Order: compute `openWorkerOutcome(request, state.workers, project)`; only when the kind is "missing" `await syncTeam()` (from ./team) once, recompute from the fresh records, then `selectWorker(outcome.workerId)` or the existing `withToast(openWorkerNotice(outcome), "error")`. "foreign" and "closed" do not resync. The listener keeps `void handleOpenWorkerRequest(request)`. Reason: the window's worker records only follow team events, and a Claude Code agent worker (dispatch, registration, finish, hand-back) emits none, so a merely behind list answered "which is not in <project>". Tests: mnemo2/src/App.openWorker.test.ts — "an open request for a worker the window has not loaded yet resyncs and selects it" and "still explains a worker the host does not know, after one resync". The test file's teamEngine mock now spreads importOriginal and serves a fake TeamTransport snapshot that the test swaps, connected with `connectTeam()` from ./store/team.
