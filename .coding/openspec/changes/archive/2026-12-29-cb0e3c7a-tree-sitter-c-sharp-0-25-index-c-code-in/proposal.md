Mnemo uses tree-sitter-c-sharp 0.25.0, and the code graph still finds every C# symbol and call it found with 0.24, including code in `#elif` and `#else` branches.

**Why.** Dependabot PR #202 (0.24.0 -> 0.25.0) was left out of v2.15.0 because a grammar bump can change what the code graph sees. Its CI is green, but the bump alone loses code.

**What 0.25 changes (measured by the lead, both grammars on tree-sitter 0.27.3, ABI 15 in both).**
- 0.24 parsed `#if` / `#elif` / `#else` as nested nodes, so declarations in every branch were in the tree. 0.25 parses only the first branch and returns everything from `#elif` or `#else` up to `#endif` as one opaque `preproc_else` token. `visit_csharp` never sees that code, so its symbols and calls vanish without an error.
- `union Shape(Circle, Square) { ... }` is now a `union_declaration` node (fields `name`, `cases`, `body`). 0.24 gave an ERROR node.
- The callee of `obj?.Maybe()` is now a `member_binding_expression` (field `name`). In 0.24 it was a `conditional_access_expression`.
- Every other node kind and field that `visit_csharp` in `src/codegraph/extract.rs` reads is unchanged.

**The fix.** Blank the conditional directive lines with spaces before parsing, so every branch parses as ordinary sibling code. Byte offsets, rows and columns stay the same, so symbols keep their true lines and node text can still be read from the original source.

**Evidence.** 1,754 files of Newtonsoft.Json and Polly (422 with `#else`/`#elif`), compared with 0.24:

| Parse | Definitions lost | Definitions gained | Calls lost | Files with parse errors |
|---|---|---|---|---|
| 0.24 (today) | - | - | - | 57 |
| 0.25 as it is | 11 | 38 | 583 | 0 |
| 0.25 with directives blanked | 2 | 40 | 305 | 4 |

The 2 definitions still lost are classes 0.24 wrongly named `HAVE_ASYNC_DISPOSABLE`. The remaining lost calls sampled come from files 0.24 could not parse cleanly, where it produced garbage names.

**Rejected.**
- Walking the text of each `preproc_else` token as its own snippet: a method outside its class body parses as a local function, and nested blocks need recursion.
- Parsing twice (raw and blanked) and merging: on the corpus it found nothing the blanked parse alone did not find.
- Staying on 0.24: 57 corpus files have parse errors there, against 4.

**Update rule.** Never merge Dependabot's branch. Cargo.lock may change only in the tree-sitter-c-sharp entry and must keep no `[[patch.unused]]`.

**Verification.** `cargo test -p mnemo --lib codegraph`, `cargo test --test integration cargo_lock_keeps`, then the `.coding/checks.toml` worker commands.
