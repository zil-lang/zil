//! P0 safety regression tests: concurrent `Vec` structural mutation
//! (`reserve`/`push`/`pop`) invalidating an active element borrow across
//! `go`, closures, helpers, and direct calls.

use std::path::PathBuf;
use zil_check::{CheckBudget, check_module};
use zil_ir::body::{
    Certificate, FunctionCertificate, decode_certificate, decode_module, encode_certificate,
    encode_module,
};
use zil_solve::{Budget as SolveBudget, solve_module};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn assert_rejected_source_raw_and_wire(name: &str, src: &str) {
    let lowered = zil_typeck::lower_source(name, src).unwrap_or_else(|e| {
        panic!("{name}: expected lowering to succeed before safety rejection, got {e:?}")
    });

    let solve_err = solve_module(&lowered.module, SolveBudget { steps: 200_000 }).expect_err(
        &format!("{name}: solver must reject container invalidation"),
    );
    assert!(
        format!("{solve_err:?}").contains("LoanConflict"),
        "{name}: expected LoanConflict from solver, got {solve_err:?}"
    );

    let forged = Certificate {
        functions: lowered
            .module
            .functions
            .iter()
            .enumerate()
            .map(|(i, _)| FunctionCertificate {
                function: zil_ir::body::FnId::from_index(i),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            })
            .collect(),
    };
    check_module(
        lowered.module.clone(),
        &forged,
        CheckBudget { steps: 200_000 },
    )
    .expect_err(&format!(
        "{name}: independent checker must reject forged raw cert"
    ));

    let mod_bytes = encode_module(&lowered.module);
    let cert_bytes = encode_certificate(&forged);
    let wire_mod = decode_module(&mod_bytes).expect("wire module decodes");
    let wire_cert = decode_certificate(&cert_bytes).expect("wire cert decodes");
    check_module(wire_mod, &wire_cert, CheckBudget { steps: 200_000 }).expect_err(&format!(
        "{name}: independent checker must reject wire module + forged cert"
    ));
}

fn assert_admitted(name: &str, src: &str) {
    let lowered = zil_typeck::lower_source(name, src)
        .unwrap_or_else(|e| panic!("{name}: expected lowering to succeed, got {e:?}"));
    let cert = solve_module(&lowered.module, SolveBudget { steps: 200_000 })
        .unwrap_or_else(|e| panic!("{name}: expected solver to admit legal program, got {e:?}"));
    check_module(lowered.module, &cert, CheckBudget { steps: 200_000 }).unwrap_or_else(|e| {
        panic!("{name}: expected independent checker to admit legal program, got {e:?}")
    });
}

#[test]
fn thread_capture_invalidates_store_rejected_source_raw_wire() {
    let path = repo_root()
        .join("tests/language-readiness/thread-life-review/thread-capture-invalidates-store.zil");
    let src = std::fs::read_to_string(&path).expect("read fixture");
    assert_rejected_source_raw_and_wire("thread-capture-invalidates-store.zil", &src);
}

#[test]
fn thread_helper_invalidates_store_rejected_source_raw_wire() {
    let path = repo_root()
        .join("tests/language-readiness/thread-life-review/thread-helper-invalidates-store.zil");
    let src = std::fs::read_to_string(&path).expect("read fixture");
    assert_rejected_source_raw_and_wire("thread-helper-invalidates-store.zil", &src);
}

#[test]
fn direct_same_function_store_reserve_while_element_borrowed_rejected() {
    let src = r#"
struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn main() -> i32 {
    var s = empty();
    s.reserve(1);
    s.push(P { r: R { code: 1 }, n: 7 });
    let item = s.at(0);
    let p = item.n^;
    s.reserve(4);
    return p.*;
}
"#;
    assert_rejected_source_raw_and_wire("direct-vec-reserve-invalidation.zil", src);
}

#[test]
fn legal_non_conflicting_thread_and_store_controls_admitted() {
    let disjoint_stores = r#"
struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn read(p: i32^) -> i32 { return p.*; }
fn main() -> i32 {
    var s1 = empty();
    var s2 = empty();
    s1.reserve(1);
    s1.push(P { r: R { code: 1 }, n: 7 });
    let item = s1.at(0);
    let p = item.n^;
    let t = go read(p);
    s2.reserve(4);
    return t.wait();
}
"#;
    assert_admitted("disjoint-vecs-go.zil", disjoint_stores);

    let readonly_query = r#"
struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn read(p: i32^) -> i32 { return p.*; }
fn main() -> i32 {
    var s = empty();
    s.reserve(1);
    s.push(P { r: R { code: 1 }, n: 7 });
    let item = s.at(0);
    let p = item.n^;
    let t = go read(p);
    let n = s.len();
    let parent = if n > 0 { 1 } else { 0 };
    return t.wait() + parent;
}
"#;
    assert_admitted("readonly-vec-len-go.zil", readonly_query);

    let nll_sequential = r#"
struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn main() -> i32 {
    var s = empty();
    s.reserve(1);
    s.push(P { r: R { code: 1 }, n: 7 });
    let item = s.at(0);
    let v = item.n;
    s.reserve(4);
    return v;
}
"#;
    assert_admitted("nll-sequential-vec-reserve.zil", nll_sequential);

    let unrelated_ref_helper = r#"
struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn read(p: i32^) -> i32 { return p.*; }
fn run(p: i32^, s: Vec<P>~) -> i32 {
    let t = go read(p);
    s.reserve(4);
    return t.wait();
}
fn main() -> i32 {
    var s = empty();
    let x: i32 = 42;
    return run(x^, s~);
}
"#;
    assert_admitted("unrelated-ref-helper-go.zil", unrelated_ref_helper);
}
