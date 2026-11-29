+++
title = "host reconcile decides references after listing, and a release names its branch"
created = "2026-11-27"
evidence = "regression test a_live_remote_workers_branch_survives_reconcile_and_releases (team/tests.rs), proven red without the fix; node test a_stale_release_leaves_the_pools_new_worker_alone (src/remote/repo.rs); independent audit found no remaining interleaving"
+++

TeamRuntime::reconcile_hosts must decide whether a node checkout is in use only AFTER it has listed the node's checkouts: per listed checkout it checks the dispatch reservation first, then reads the worker records fresh (node_checkout_referenced). A dispatch reserves its branch before preparing the node checkout and drops the reservation only once the record names it, so this order never takes a live worker's checkout for an orphan; reading records before the listing did, and the release then deleted the live worker's branch (git bundle "unknown revision" at check or merge). A live record's own branch on that node also counts as a reference. Every checkout.release names the branch it saw (CheckoutRelease.branch, optional and serde-default for older hubs and nodes); the node does nothing when the checkout is on another branch by then, so a late release cannot delete the branch of a worker that reused the pool folder.
