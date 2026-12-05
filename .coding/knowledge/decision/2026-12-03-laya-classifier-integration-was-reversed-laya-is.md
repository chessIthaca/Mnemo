+++
title = "Laya classifier integration was reversed — Laya is removed from Mnemo"
supersedes = "2027-01-11-laya-classifier-integration-optional-opt-in-queu"
created = "2026-12-03"
evidence = "src/host/laya.rs and src/memory/classifier.rs no longer exist; CHANGELOG [Unreleased] Removed."
+++

The opt-in Laya "System 1" classifier chain (foundation, managed runtime, memory auto-typing, failure triage, tool-choice steering, per-turn routing, reflex, dispatch routing) was removed in 2026-12 after measurement showed it did not beat the lead's own tier pick. The lead picks the tier, and a kNN over past dispatch outcomes is only a hint. See "DECISION: Laya is removed; the lead picks the tier and a kNN over past outcomes is only a hint".
