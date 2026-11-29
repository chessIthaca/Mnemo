+++
title = "land several reviewed branches with one check run by stacking them"
created = "2026-11-29"
evidence = "2026-11-28: budget01 carried seam groups C, D and E, the hook fix and step 20 in one check run; checkList15a and trainPark18a passed on merge train 7887b06d."
+++

When several reviewed workers queue for full check runs, merge their branches into the one that builds on the others (the newest stack), fix any API breaks at the seams, re-review that tip, and stop the superseded workers. One run then lands them all. Since step 25 (2026-11-28), team_stop drops a stopped worker's queued run and cancels its running one. Before that, stopped workers' queued runs still ran for 20 min each. A merge train does the same thing on its own when two or more reviewed workers wait together.
