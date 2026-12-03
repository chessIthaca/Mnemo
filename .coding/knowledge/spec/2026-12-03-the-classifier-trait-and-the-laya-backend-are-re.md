+++
title = "The Classifier trait and the Laya backend are removed"
supersedes = "2027-01-11-laya-classifier-foundation-opt-in-classifier-tra-4"
created = "2026-12-03"
evidence = "src/memory/mod.rs declares no classifier module."
+++

src/memory/classifier.rs (Classifier, ClassifierStatus, ClassifierSlot, LayaClassifier, NoClassifier, Question and Answer) is deleted, and no part of the kernel or app holds a classifier. See "DECISION: Laya classifier integration was reversed — Laya is removed from Mnemo".
