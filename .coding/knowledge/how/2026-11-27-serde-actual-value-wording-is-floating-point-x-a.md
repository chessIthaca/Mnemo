+++
title = "serde actual-value wording is \"floating point `x`\" and \"character `x`\", not \"float\"/\"char\""
created = "2026-11-27"
evidence = "src/tool/error_message.rs actual_word maps \"floating\" and \"character\"; a real error reads \"invalid type: floating point `1.5`, expected u64\"; test a_float_actual_from_serde_reads_as_a_number pins it."
+++

When mapping serde's `invalid type:` ACTUAL side by its first word, two `Unexpected` Display forms are compound and do NOT lead with the short kind word: `Unexpected::Float` renders "floating point `1.5`" and `Unexpected::Char` renders "character `x`". Arms keyed on "float" / "char" are unreachable from a real serde_json error. The other forms already lead with the arm word: "boolean `x`", "integer `x`", "string \"x\"", "sequence", "map", "byte array" (first word "byte"), "unit value" (first word "unit"). Variant words ("unit variant", "newtype struct", "Option value", "tuple variant", "struct variant", "enum") are not reachable from a serde_json tool-argument error.
