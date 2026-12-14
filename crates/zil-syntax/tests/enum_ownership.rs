use zil_base::{FileId, ModuleId, SourceUnit};
use zil_syntax::parse;

fn assert_rejected(source: &str, expected_code: &str) {
    let unit = SourceUnit::new(FileId(0), ModuleId(0), "retired.zil", source);
    let out = parse(&unit);
    assert!(
        out.diagnostics.iter().any(|d| d.code == expected_code),
        "expected {expected_code} for `{source}`, got: {:?}",
        out.diagnostics
    );
}

#[test]
fn retired_manages_is_rejected_on_enum_and_struct_fields() {
    assert_rejected(
        "enum E { Nil, Several(i32, manages R) }",
        "E-PARSE-RETIRED-MANAGES",
    );
    assert_rejected("struct S { manages inner: i32 }", "E-PARSE-RETIRED-MANAGES");
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "type_err.zil",
        "fn invalid(value: manages R) {}",
    );
    assert!(parse(&unit).into_result().is_err());
}

#[test]
fn retired_resource_package_give_and_contract_are_rejected_with_hints() {
    assert_rejected("resource R { x: i32 }", "E-PARSE-RETIRED-AGGREGATE");
    assert_rejected("package P { x: i32 }", "E-PARSE-RETIRED-AGGREGATE");
    assert_rejected("fn f(give x: i32) { }", "E-PARSE-RETIRED-GIVE");
    assert_rejected(
        "fn f(x: i32) -> i32 { return give x }",
        "E-PARSE-RETIRED-GIVE",
    );
    assert_rejected(
        "fn f() contract { effects(ffi); } { }",
        "E-PARSE-RETIRED-CONTRACT",
    );
}
