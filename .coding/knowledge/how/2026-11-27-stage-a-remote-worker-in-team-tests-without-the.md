+++
title = "stage a remote worker in team tests without the reconcile race"
created = "2026-11-27"
evidence = "merged_remote_worker_has_no_offline_mark failed twice in loaded workspace checks; the cause was reproduced before the fix"
+++

In the Mnemo2 team tests, a Rig with hosts attached runs TeamRuntime::reconcile_hosts at once and whenever a link changes. Reconcile releases any worker checkout on a node that no live worker record references, and releasing it deletes that worker's branch. A test that prepares a node checkout (rig.worker_on_node) before it adds the worker's record to team.records races reconcile: under load the merge fails with git bundle "unknown revision", or removing the checkout fails with os error 32. Use the stage_worker_on_node helper in team/tests.rs, which reserves the branch on team.remote and holds team.records while the node checkout is prepared, and reserve the branch around any manual prepare and remove, as block_node_checkout does. Tests in check_run.rs, claude_node.rs and merge.rs that prepare node checkouts may share the window.

Amended 2026-11-27: The race behind these failures was in product code, not only in test staging: reconcile_hosts read the records before listing the node's checkouts, so even a real dispatch could lose its checkout. Reconcile now decides references after the listing (see the SPEC "host reconcile decides references after listing, and a release names its branch"). stage_worker_on_node is still the right way to stage a remote worker in tests, but a test no longer needs it to avoid losing a live worker's branch to reconcile.
