+++
title = "worker ids for team_dispatch must differ in their first 8 characters"
created = "2026-12-09"
evidence = "A team_dispatch on 2026-12-09 was refused with \"worker ID prefix collides with an existing ...\" for a second id sharing its first 8 characters with a merged worker; an id with a different start was accepted."
commit = "6458ed97e4c6e59a3fcfd470f320a170b41f4a52"
+++

Mnemo2 names a worker's git branch after the first 8 characters of its worker_id. team_dispatch refuses an id whose 8-character prefix matches an existing worker branch, and the branch of an already merged worker counts too. So numbering only the tail of a shared stem (fooBarBaz01, then fooBarBaz02) is refused. Vary the start of the id per step instead.
