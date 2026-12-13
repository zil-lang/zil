# Error union construction

The authority for `T!E` is `_zil_design.md` (`ZIL-SYNTAX`) and [`spec/syntax.md`](syntax.md). Its success (`T`) and error (`E`) alternatives retain separate tags even when their complete payload types are equal.

`.ok(value)` constructs the success alternative of an expected `T!E`; `.err(value)` constructs its error alternative. Both require an expected `T!E` type from context (return type, annotated `let`/`var`, parameter, or field) and check the argument against the selected payload type. Legacy `error_ok` and `error_err` are retired and rejected with a migration diagnostic. These operations lower to `MakeErrorUnion { is_error, .. }`; a spelling does not grant a new ownership, borrowing or cleanup permission.

```zil
fn success(value:i32)->i32!i32 {
    return .ok(value)
}
fn failure(value:i32)->i32!i32 {
    return .err(value)
}
```

Ordinary implicit injection still requires a unique alternative in its checking context (including unique member injection into an anonymous-union error arm `T!(E1 | E2)`). A bare value with both alternatives equal remains ambiguous. When a generic definition has selected one alternative using its actual symbolic payload type, that choice is retained before substitution; an instance in which its two formal alternatives become equal does not guess again or change the tag. This applies to ordinary generic bodies, arrow returns, annotated locals, actual generic call arguments, trait defaults and generic impl recipes. A call argument retains its unique choice only after its complete symbolic constraints are solved; matching source spans or eventual concrete type equality cannot supply a missing definition-time choice. Unused definitions must prove their declared typing obligations.

Only the selected actual payload is constructed, transferred and cleaned. Owning payloads obey ordinary prepared-value, move, active-tag and exactly-once cleanup rules. `.ok(pattern)` and `.err(pattern)` observe the actual tag before reading or consuming a payload. Kernel validation does not infer a tag from payload type equality; reachable wrong-arm reads and missing live obligations remain errors. A verifier may exclude an edge only from its own current, complete, initialized actual-tag proof, invalidating stale observations on relevant transfers, writes and calls. Structure and instruction typing remain checked throughout the original CFG.

The constructor does not expand the admitted payload families, add implicit conversions, or turn unknown/partial content into an empty alternative. CT transport preserves the selected arm and payload types; evaluation requires the existing CT value and operation rules.
