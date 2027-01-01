+++
title = "what Anthropic's plugin directory demands before Mnemo can be listed"
created = "2027-01-01"
evidence = "Validate run in the portal on 2027-01-01 against main of release 2.17.1, and the portal's Help and appeals page read the same day."
sources = ["plan:5c047586", "file:mnemo2/plugin/.mcp.json", "file:mnemo2/plugin/hooks/hooks.json"]
commit = "863d6f3724f9ced001db778f47e7ca55c61f1eb8"
+++

The portal's own Validate step (claude.ai/directory/manage, Submit new, Plugin bundle, repository chessIthaca/Mnemo, path mnemo2/plugin) checks more than `claude plugin validate` and the published checklist do. It needs no GitHub connection for a public repository and submits nothing.

Rules found there that the published pages do not state:
- Hooks of any type and MCP servers that run on the user's computer are accepted only from Verified organizations. Mnemo's plugin is both, so without Verified status it cannot be listed in a useful form, whatever its code looks like.
- Verified means "a real company": a paid plan, a domain proven by a DNS TXT record, then a person at Anthropic checks that legal name and website match the domain and that in the past 12 months no listing was taken down and no rejection was upheld on appeal. Request it under Help and appeals in the portal. A losing appeal therefore costs more than waiting.
- The name `mnemo` is refused as too close to the connector "mem0" and the plugin "Mneme". A Verified organization may use its own brand name that the naming rules would block.
- The icon is taken only the first time the plugin is saved or submitted.

The route that works without any of this is Mnemo's own marketplace on GitHub.
