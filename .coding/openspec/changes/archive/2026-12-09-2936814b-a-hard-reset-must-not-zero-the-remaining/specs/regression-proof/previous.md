# regression-proof: text before plan 2936814b

## Section: Purpose

What a change must be able to show before it is called done: the regression test a defect fix carries and the red check that proves it fails without the fix, the check runs a review relies on being recorded against the exact tip, how a flaky failure is told apart from a real one, the mutation run and the post-merge sweep, and the warning-free build that makes a green run mean what it says. `check-runs` owns how a command is executed, `review-findings` owns what a review records and `merge-gate` owns the merge decision; this capability owns what a test proves and where that proof is kept.
