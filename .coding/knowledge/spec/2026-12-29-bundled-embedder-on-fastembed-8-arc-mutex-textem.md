+++
title = "bundled embedder on fastembed 8 — Arc<Mutex<TextEmbedding>> invariants, unchanged vectors and the feature-gated-bump rule"
supersedes = "2027-01-11-bundled-embedder-on-fastembed-7-arc-mutex-textem"
created = "2026-12-29"
evidence = "Vector comparison of both versions on 9 texts for four models; 60 of 60 rows of the project's real memory store re-embedded bit-identically"
sources = ["file:src/memory/embedder.rs", "file:src/memory/mod.rs", "plan:c55937b8", "commit:7cecd89d"]
commit = "43801a378de0e13388d5adb663fcbe06f5e5edc7"
+++

The bundled embedder (src/memory/embedder.rs) runs on fastembed 8 with tokenizers 1.0.

- The model is `Arc<std::sync::Mutex<fastembed::TextEmbedding>>` because `TextEmbedding::embed` takes `&mut self` (since 7.0). The lock guard lives and dies inside the sync `spawn_blocking` closure and must never cross an `.await`. Concurrent recalls serialize on it by design: one ONNX instance, one inference at a time. A panic in the closure gives a zero vector and status Fallback.
- Construction uses `fastembed::TextInitOptions::new(model).with_cache_dir(...)`; `InitOptions` is a deprecated alias and `#![deny(warnings)]` makes it an error. A user-set HF_HOME wins over `with_cache_dir`.
- fastembed 7.8.2 -> 8.1.2 changed no vector: bit-identical for nomic-embed-text-v1.5, jina-embeddings-v2-base-code, all-MiniLM-L6-v2 and bge-small-en-v1.5 (bge-base-en-v1.5 not compared), so no re-embed was needed.
- Trap for a later update: `reembed_if_needed` compares only the stored model id and dimension. If a library update changes the vectors under the same model id, nothing re-embeds. Then the stored `embed_model` value must change too. So compare vectors old against new before every fastembed, tokenizers or ort major update.
- A feature-gated dependency bump needs a run with the feature on (`cargo test --workspace` selects `embeddings` through the app crate).
