//! Regression tests for GitHub Issue #349:
//! Struct/variant field default expressions and cross-module constants must
//! resolve strictly in their defining module's lexical scope without leaking
//! caller locals, closures, loops, generics, `Self`, or `trust {}` blocks.

use zil_base::{FileId, ModuleId, SourceUnit};
use zil_syntax::parse;
use zil_typeck::{Limits, ModuleInput, lower_program, module_export_signature_fp};

fn check_program_ok(mods: &[(&str, &str)]) {
    let parsed: Vec<(String, zil_syntax::ParseResult)> = mods
        .iter()
        .enumerate()
        .map(|(i, (path, src))| {
            let unit = SourceUnit::new(
                FileId(i as u32),
                ModuleId(i as u32),
                format!("{}.zil", if path.is_empty() { "main" } else { path }),
                *src,
            );
            let p = parse(&unit);
            assert!(
                p.diagnostics.is_empty(),
                "parse errors in `{path}`: {:?}",
                p.diagnostics
            );
            ((*path).to_string(), p)
        })
        .collect();
    let inputs: Vec<ModuleInput<'_>> = parsed
        .iter()
        .map(|(path, p)| ModuleInput {
            path: path.clone(),
            ast: &p.module,
            resolved_imports: None,
        })
        .collect();
    let res = lower_program(&inputs, Limits::default(), None);
    assert!(
        res.is_ok(),
        "expected typecheck success, got: {:?}",
        res.err()
    );
}

fn check_program_err(mods: &[(&str, &str)], expected_code: &str) {
    let parsed: Vec<(String, zil_syntax::ParseResult)> = mods
        .iter()
        .enumerate()
        .map(|(i, (path, src))| {
            let unit = SourceUnit::new(
                FileId(i as u32),
                ModuleId(i as u32),
                format!("{}.zil", if path.is_empty() { "main" } else { path }),
                *src,
            );
            let p = parse(&unit);
            assert!(
                p.diagnostics.is_empty(),
                "parse errors in `{path}`: {:?}",
                p.diagnostics
            );
            ((*path).to_string(), p)
        })
        .collect();
    let inputs: Vec<ModuleInput<'_>> = parsed
        .iter()
        .map(|(path, p)| ModuleInput {
            path: path.clone(),
            ast: &p.module,
            resolved_imports: None,
        })
        .collect();
    let errs =
        lower_program(&inputs, Limits::default(), None).expect_err("expected typecheck rejection");
    assert!(
        errs.iter().any(|d| d.code == expected_code),
        "expected diagnostic `{expected_code}`, got: {errs:?}"
    );
}

#[test]
fn cross_module_defaults_resolve_assoc_free_const_imported_private_and_self() {
    let pkg_c = r#"
pub fn make_tag() -> i32 { return 7; }
"#;
    let pkg_a = r#"
import pkg_c;

const DEFAULT_BIAS: i32 = 10;

fn private_offset() -> i32 { return 3; }

struct HiddenInner {
    secret: i32,
}

pub struct Helper {
    pub v: i32,
}
impl Helper {
    pub fn zero() -> Helper { return Helper { v: 0 }; }
    fn hidden_three() -> i32 {
        let h = HiddenInner { secret: 3 };
        return h.secret;
    }
}

pub struct Props {
    pub label: [u8]^,
    pub enabled: bool = true,
    pub helper: Helper = Helper.zero(),
    pub bias: i32 = DEFAULT_BIAS,
    pub offset: i32 = private_offset() + Helper.hidden_three(),
    pub tag: i32 = pkg_c.make_tag(),
    pub from_self: i32 = Self.default_self_val(),
}
impl Props {
    pub fn default_self_val() -> i32 { return 5; }
}

pub enum Action {
    Click {
        pub x: i32,
        pub tag: i32 = pkg_c.make_tag(),
        pub helper: Helper = Helper.zero(),
    },
}

pub struct Takeable {
    pub helper: Helper = Helper.zero(),
    pub bias: i32 = DEFAULT_BIAS,
}

pub fn use_props(p: Props) -> i32 {
    if p.enabled {
        return p.helper.v + p.bias + p.offset + p.tag + p.from_self + i32(p.label.len());
    }
    return -1;
}

pub fn use_action(a: Action) -> i32 {
    a match {
        Action.Click { x, tag, helper } => return x + tag + helper.v,
    }
}
"#;
    let app = r#"
import pkg_a;

struct CallerHost {
    pub dummy: i32,
}
impl CallerHost {
    pub fn default_self_val() -> i32 { return 999; }
    pub fn run(self) -> i32 {
        // Contextual record literal inside CallerHost method must NOT confuse Self.
        let a = pkg_a.use_props(.{ label: "hi" });
        // Explicit struct literal without importing Helper or pkg_c.
        let p = pkg_a.Props { label: "ok" };
        let b = pkg_a.use_props(p);
        // Enum record variant default resolved in pkg_a.
        let c = pkg_a.use_action(pkg_a.Action.Click { x: 1 });
        // `take` invokes `default_value_expr` for cross-module record defaults.
        var t = pkg_a.Takeable { bias: 99 };
        let _old = take(t);
        return a + b + c + t.bias + t.helper.v;
    }
}

fn main() -> i32 {
    let h = CallerHost { dummy: 0 };
    return h.run();
}
"#;
    check_program_ok(&[("pkg_c", pkg_c), ("pkg_a", pkg_a), ("", app)]);
}

#[test]
fn cross_module_generic_struct_defaults_and_caller_generic_isolation() {
    let pkg_a = r#"
pub struct T {
    pub v: i32,
}
impl T {
    pub fn zero() -> T { return T { v: 4 }; }
}

pub struct Helper {
    pub v: i32,
}
impl Helper {
    pub fn zero() -> Helper { return Helper { v: 2 }; }
}

pub struct Opts<U> {
    pub label: [u8]^,
    pub val: Option<U> = Option.None(),
    pub explicit_opt: Option<U> = Option.<U>.None(),
    pub tag: Helper = Helper.zero(),
}

pub struct UsesStructT {
    pub label: [u8]^,
    pub t: T = T.zero(),
}

pub fn use_opts<U>(o: Opts<U>) -> i32 {
    return o.tag.v + i32(o.label.len());
}
"#;
    let app = r#"
import pkg_a;

fn in_generic_caller<T, V>(x: T, y: V) -> i32 {
    let _ = x;
    let _ = y;
    // Caller's generic param `T` must NOT shadow `pkg_a.T` in `UsesStructT`'s default.
    let s = pkg_a.UsesStructT { label: "ab" };
    // Generic struct with omitted Option<U> and Helper defaults from a generic caller.
    let o1: pkg_a.Opts<V> = .{ label: "xy" };
    let o2 = pkg_a.Opts.<i32> { label: "z" };
    return s.t.v + pkg_a.use_opts(o1) + pkg_a.use_opts(o2);
}

fn main() -> i32 {
    return in_generic_caller(1, 2);
}
"#;
    check_program_ok(&[("pkg_a", pkg_a), ("", app)]);
}

#[test]
fn cross_module_const_calling_associated_function_and_struct_default() {
    let pkg_a = r#"
pub struct Helper {
    pub v: i32,
}
impl Helper {
    pub fn zero() -> Helper { return Helper { v: 7 }; }
}
pub struct Props {
    pub tag: i32,
    pub helper: Helper = Helper.zero(),
}
pub const DEFAULT_HELPER: Helper = Helper.zero();
pub const DEFAULT_PROPS: Props = Props { tag: 3 };
"#;
    let app = r#"
import pkg_a;

fn main() -> i32 {
    let h = pkg_a.DEFAULT_HELPER;
    let p = pkg_a.DEFAULT_PROPS;
    return h.v + p.tag + p.helper.v;
}
"#;
    check_program_ok(&[("pkg_a", pkg_a), ("", app)]);
}

#[test]
fn lexical_hygiene_rejects_caller_local_trust_break_return_private_and_cycles() {
    // 1. Default referencing a caller's local variable must fail with E-NAME-UNRESOLVED.
    let pkg_local = r#"
pub struct Bad {
    pub x: i32 = caller_local,
}
"#;
    let app_local = r#"
import pkg_local;
fn main() -> i32 {
    let caller_local: i32 = 42;
    let _ = caller_local;
    let b = pkg_local.Bad {};
    return b.x;
}
"#;
    check_program_err(
        &[("pkg_local", pkg_local), ("", app_local)],
        "E-NAME-UNRESOLVED",
    );

    // 2. Default calling a `with trust` function without its own `trust {}` must fail
    //    even when constructed inside the caller's `trust {}` block.
    let pkg_trust = r#"
fn danger() -> i32 with trust { return 1; }
pub struct BadTrust {
    pub x: i32 = danger(),
}
"#;
    let app_trust = r#"
import pkg_trust;
fn main() -> i32 {
    let b = trust { pkg_trust.BadTrust {} };
    return b.x;
}
"#;
    check_program_err(
        &[("pkg_trust", pkg_trust), ("", app_trust)],
        "E-UNSAFE-REQUIRED",
    );

    // 3. Default attempting to `break` out of caller's loop must fail with E-LOOP-CONTROL.
    let pkg_break = r#"
pub struct BadBreak {
    pub x: i32 = { break; 1 },
}
"#;
    let app_break = r#"
import pkg_break;
fn main() -> i32 {
    var i: i32 = 0;
    while i < 1 {
        let _ = pkg_break.BadBreak {};
        i = i + 1;
    }
    return 0;
}
"#;
    check_program_err(
        &[("pkg_break", pkg_break), ("", app_break)],
        "E-LOOP-CONTROL",
    );

    // 4. Default attempting to `return` out of caller's function must fail with E-LOOP-CONTROL.
    let pkg_ret = r#"
pub struct BadRet {
    pub x: i32 = { return 7; },
}
"#;
    let app_ret = r#"
import pkg_ret;
fn main() -> i32 {
    let b = pkg_ret.BadRet {};
    return b.x;
}
"#;
    check_program_err(&[("pkg_ret", pkg_ret), ("", app_ret)], "E-LOOP-CONTROL");

    // 5. Private field on cross-module struct still produces E-VISIBILITY even with a default.
    let pkg_priv = r#"
pub struct HasPriv {
    pub a: i32,
    secret: i32 = 9,
}
"#;
    let app_priv = r#"
import pkg_priv;
fn main() -> i32 {
    let s = pkg_priv.HasPriv { a: 1 };
    return s.a;
}
"#;
    check_program_err(&[("pkg_priv", pkg_priv), ("", app_priv)], "E-VISIBILITY");

    // 6. Cyclic struct field defaults error cleanly instead of recursing infinitely.
    let pkg_cycle = r#"
pub struct A {
    pub x: i32 = B {}.y,
}
pub struct B {
    pub y: i32 = A {}.x,
}
"#;
    let app_cycle = r#"
import pkg_cycle;
fn main() -> i32 {
    let a = pkg_cycle.A {};
    return a.x;
}
"#;
    check_program_err(
        &[("pkg_cycle", pkg_cycle), ("", app_cycle)],
        "E-NAME-UNRESOLVED",
    );
}

#[test]
fn export_signature_fp_invalidates_on_field_default_and_private_default_helper_edit() {
    let v1 = r#"
fn helper() -> i32 { return 1; }
pub struct Props {
    pub v: i32 = helper(),
}
"#;
    let v2_default_expr = r#"
fn helper() -> i32 { return 1; }
pub struct Props {
    pub v: i32 = helper() + 1,
}
"#;
    let v3_priv_helper_edit = r#"
fn helper() -> i32 { return 2; }
pub struct Props {
    pub v: i32 = helper(),
}
"#;
    let parse_src = |src: &str| {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), "pkg_a.zil", src);
        let p = parse(&unit);
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        p.module
    };
    let m1 = parse_src(v1);
    let m2 = parse_src(v2_default_expr);
    let m3 = parse_src(v3_priv_helper_edit);

    let fp1 = module_export_signature_fp("pkg_a", &m1, v1);
    let fp2 = module_export_signature_fp("pkg_a", &m2, v2_default_expr);
    let fp3 = module_export_signature_fp("pkg_a", &m3, v3_priv_helper_edit);

    assert_ne!(
        fp1, fp2,
        "editing struct field default expression must change module_export_signature_fp"
    );
    assert_ne!(
        fp1, fp3,
        "editing private helper reachable from struct field default must change module_export_signature_fp"
    );
}
