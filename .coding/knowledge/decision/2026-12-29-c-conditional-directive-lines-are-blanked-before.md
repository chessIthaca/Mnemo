+++
title = "C# conditional directive lines are blanked before tree-sitter parses the file"
created = "2026-12-29"
evidence = "Corpus comparison of both grammar versions on 1,754 real C# files; test csharp_indexes_every_conditional_branch"
sources = ["file:src/codegraph/extract.rs", "test:csharp_indexes_every_conditional_branch", "plan:cb0e3c7a", "commit:577b50c0"]
commit = "43801a378de0e13388d5adb663fcbe06f5e5edc7"
+++

tree-sitter-c-sharp 0.25 parses only the first branch of `#if` and returns everything from `#elif`/`#else` to `#endif` as one opaque `preproc_else` token. Symbols and calls there vanish with no error, and a plain version bump still passes CI. So `blank_csharp_conditionals` in src/codegraph/extract.rs replaces each `#if`/`#elif`/`#else`/`#endif` line with spaces (same byte length, line endings kept) in the text given to the parser only; names and lines are still read from the original source.

Measured on 1,754 files of Newtonsoft.Json and Polly against grammar 0.24: bare 0.25 lost 11 definitions and 583 calls; with blanking 2 definitions (both names 0.24 had misread) and 305 calls (the sampled ones were garbage names from files 0.24 could not parse). Files with parse errors: 57 on 0.24, 4 with blanking.

Rejected: parsing each `preproc_else` token as its own snippet (a method outside its class parses as a local function), parsing twice and merging (found nothing extra), staying on 0.24.

How to check the next grammar bump: green CI is not enough. Compare definitions and calls per file between the two grammar versions on a real corpus, and raise EXTRACTOR_VERSION when what is recorded changes.
