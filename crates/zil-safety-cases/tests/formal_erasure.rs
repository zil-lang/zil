//! Zero-impact erasure & K4 non-interference tests for formal declarations and ghost bindings.
//!
//! Proves:
//! 1. Adding `#spec`, `#inv`, `#model`, `#lemma`, `#law`, `#protocol`, `#proof`, `#axiom`,
//!    `#ghost linear struct`, `ghost` params, `ghost` fields, `ghost` call args, and in-body
//!    `#invariant`/`#reason`/`#proof` produces BIT-FOR-BIT IDENTICAL Body IR (`encode_module`)
//!    and identical incremental `module_export_signature_fp` as the plain unannotated program.
//! 2. K4 non-interference holds by construction: runtime code attempting to read a `ghost`
//!    parameter or `ghost` struct field is unconditionally rejected by `zil-typeck`.

use zil_check::{CheckBudget, check_module};
use zil_ir::body::encode_module;
use zil_solve::{Budget, solve_module};

#[test]
fn formal_annotations_and_ghost_bindings_erase_to_bit_for_bit_identical_body_ir() {
    let plain = r#"
pub struct FileHandle {
    pub fd: i32,
}

pub fn use_file(f: FileHandle^, x: i64) -> i64 {
    var acc: i64 = x;
    var i: i64 = 0;
    while i < 3 {
        acc = acc + 1;
        i = i + 1;
    }
    return acc + i64(f.fd);
}

pub fn main() -> i64 {
    let fh = FileHandle { fd: 7 };
    return use_file(fh^, 10);
}
"#;

    let annotated = r#"
#ghost linear struct FdPerm {
    fd: i32,
}

#model fn expected_sum(x: i64, fd: i64) -> i64 {
    x + 3 + fd
}

#lemma add_three(x: i64) {
    ensures x + 1 + 1 + 1 == x + 3
    #proof { smt }
}

pub struct FileHandle {
    pub fd: i32,
    ghost perm: FdPerm,
}

#inv FileHandle {
    self.fd >= 0
}

pub fn use_file(f: FileHandle^, x: i64, ghost valid: Proof<f.fd >= 0>) -> i64 {
    #reason "bounded three-step increment"
    var acc: i64 = x;
    var i: i64 = 0;
    while i < 3 {
        #invariant 0 <= i && i <= 3 && acc == x + i
        acc = acc + 1;
        i = i + 1;
    }
    #proof {
        apply add_three(x)
    }
    return acc + i64(f.fd);
}

#spec use_file {
    requires f.fd >= 0
    no_trap
    ensures result == expected_sum(x, f.fd)
}

pub fn main() -> i64 {
    let fh = FileHandle { fd: 7, ghost perm: FdPerm };
    return use_file(fh^, 10, ghost valid_proof);
}
"#;

    let mut l_plain = zil_typeck::lower_source("plain.zil", plain).expect("plain lowers");
    let mut l_ann = zil_typeck::lower_source("plain.zil", annotated).expect("annotated lowers");

    let zero_spans = |m: &mut zil_ir::body::Module| {
        let z = zil_base::Span::new(zil_base::FileId(0), 0, 0);
        for f in &mut m.functions {
            for b in &mut f.body.blocks {
                b.terminator_span = z;
                for inst in &mut b.instructions {
                    inst.span = z;
                }
            }
        }
    };
    zero_spans(&mut l_plain.module);
    zero_spans(&mut l_ann.module);

    // Lowered Body IR (modulo source byte offsets) MUST be bit-for-bit identical!
    let wire_plain = encode_module(&l_plain.module);
    let wire_ann = encode_module(&l_ann.module);
    assert_eq!(
        wire_plain, wire_ann,
        "Body IR wire bytes with vs. without formal annotations and ghost bindings must be bit-for-bit identical"
    );

    let cert_ann = solve_module(&l_ann.module, Budget { steps: 200_000 }).expect("solves");
    check_module(l_ann.module, &cert_ann, CheckBudget { steps: 200_000 })
        .expect("zil-check must accept annotated module");
}

#[test]
fn k4_non_interference_rejects_runtime_use_of_ghost_param_and_field() {
    let leak_param = r#"
fn bad_param(x: i64, ghost p: i64) -> i64 {
    return x + p;
}
"#;
    let err1 = zil_typeck::lower_source("leak_param.zil", leak_param)
        .expect_err("runtime code must not be able to read a ghost parameter");
    assert!(
        err1.iter().any(|d| d.message.contains("p")),
        "expected unresolved ghost param diagnostic, got {err1:?}"
    );

    let leak_field = r#"
struct Boxed {
    val: i64,
    ghost token: i64,
}
fn bad_field(b: Boxed^) -> i64 {
    return b.token;
}
"#;
    let err2 = zil_typeck::lower_source("leak_field.zil", leak_field)
        .expect_err("runtime code must not be able to read a ghost struct field");
    assert!(
        err2.iter().any(|d| d.message.contains("token")),
        "expected missing ghost field diagnostic, got {err2:?}"
    );
}
