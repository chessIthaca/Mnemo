+++
title = "wait for the regression-proof notice before running tests in a bug-fix worker's checkout"
created = "2026-12-09"
evidence = "On 2026-12-09 a lead run of a policy ratchet in a bug-fix worker's pool checkout failed while a concurrent rebuild interrupted the auto proof. The same test passed at the clean tip minutes later, and team_status had no proof check. A team_prove_regression rerun then recorded red at the tip."
commit = "0cdfc58bb7283dc834057aecc9c90eea89cc7df9"
+++

After a bug_fixing worker's turn, Mnemo runs the regression proof by itself in that worker's own checkout. The proof reverse-applies the change's source hunks, reruns the regression test, then restores the tip. A lead test run in that checkout before the proof notice can read the reversed sources and fail for no real reason, typically a source-scanning test or any test that reads files at runtime. Git status can already look clean again by the time you check.

If Mnemo2 is restarted mid-proof (for example by `npm run rebuild:mnemo2` from another session), the proof is lost: the startup repair restores the checkout, but no "regression test fails without the fix" check is recorded.

So before testing in a bug-fix worker's checkout, wait for the "regression proof for <worker>: ..." notice. If team_status shows no proof check or finding on the tip and nothing is running, start it again with team_prove_regression.
