# regression-proof: sections edited by plan 2936814b

## Purpose
Purpose names the policy ratchets, now that the synced-temp rule joins the warning-free build there

What a change must be able to show before it is called done: the regression test a defect fix carries and the red check that proves it fails without the fix, the check runs a review relies on being recorded against the exact tip, how a flaky failure is told apart from a real one, the mutation run and the post-merge sweep, the warning-free build that makes a green run mean what it says, and the source ratchets in tests/integration/policy.rs that hold rules no behaviour test can observe, such as syncing a temp before it replaces a live file. `check-runs` owns how a command is executed, `review-findings` owns what a review records and `merge-gate` owns the merge decision; this capability owns what a test proves, where that proof is kept, and the policy ratchets that guard the code itself.
