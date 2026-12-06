## ADDED Requirements

### Requirement: The waiter can follow notices without exiting
`mnemo2-mcp wait --follow` SHALL print every notice as one line and keep running, draining a notice only when it is printed, and SHALL exit with a final stopped line when no Mnemo2 instance answers for five minutes or the lead is released.

**Why:** The plain waiter exits after the first notice, so the lead restarted it about 850 times in FactoryGame. A line-per-notice follower works with Claude Code's Monitor tool, which wakes the lead per line, removing the restart round trip. Rejected: pushing notices only through the PostToolUse hook (it fires only when the lead is already calling tools).

#### Scenario: Two notices
- **WHEN** two notices arrive while wait --follow runs
- **THEN** two lines are printed and the process keeps running

