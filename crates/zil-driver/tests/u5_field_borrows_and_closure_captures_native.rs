//! End-to-end dual-backend native execution, safety rejection, and Raw/Wire
//! valid-certificate `zil-check` proof tests for Wave 3 Batch U5:
//! 1. Per-field borrow tracking for `Struct`/`Package`/`Tuple` (G3.4):
//!    - Overwriting field `a` with a new borrow releases the old borrow on `x`
//!      so `x` can be mutated while field `b` remains live.
//!    - Soundness negatives: dangling borrowed field escape (`ReturnsLocalBorrow`),
//!      mutating `y` while borrowed field `b` still holds `&y` (`LoanConflict`).
//!    - Raw/Wire valid-certificate `zil-check` proof: overwriting field 0 releases
//!      loan 0 (accepted by Solver + `zil-check` with valid cert) vs mutating
//!      field 1's still-borrowed target (rejected by Solver + `zil-check` with
//!      valid cert and exact `ViolationKind::LoanConflict`).
//! 2. Closure capture precision (G3.5):
//!    - Read-only capture of `var` outer locals (`&T` instead of `&mut T`),
//!      allowing simultaneous reads and multiple read-only closures over the same `var`.
//!    - By-value capture of moved owned outer locals (`ByteBuffer`, `Store`) in
//!      non-`move` closures (`FnOnce`) + `Fn`/`FnMut`/`FnOnce` consumer matrix
//!      with deterministic `Drop`.
//!    - Nested `OuterCapture` consumption for non-`Copy` owned types and `give cap.field`.
//!    - Soundness negatives: mutating `var` while read-only closure still borrows it
//!      (`LoanConflict`), double-consuming an owned captured local (`SafeReject`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ResultCategory, Span};
use zil_check::{CheckBudget, CheckErrorKind, Violation, ViolationKind, check_module};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};
use zil_ir::body::{
    AdtDef, AdtKind, AggregateKind, BinOp, Block, Body, Certificate, ConstValue, FieldDef,
    FieldIdx, FieldRef, FnId, FnRole, FnSig, Function, FunctionCertificate, GenericArgs,
    Instruction, InstructionKind, IntTy, Local, LocalDecl, Module, Mutability, Operand, ParamEnv,
    Place, PlaceRoot, Projection, Region, ResumeMode, Rvalue, Terminator, TyKind, TyTable,
    VariantDef, VariantIdx, decode_module, encode_module,
};
use zil_solve::{Budget, SolveError};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-u5-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, src).expect("write source");
    path
}

fn build_and_run_dual_output(dir: &Path, entry: &Path) -> (i32, String) {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }

    let mut expected: Option<(i32, String)> = None;
    for (label, backend, opt) in configs {
        let exe = dir.join(format!("bin-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {} ({label}): {:?}",
            entry.display(),
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert!(
            out.stderr.is_empty(),
            "unexpected stderr ({label}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
        let res = (code, stdout);
        if let Some(prev) = &expected {
            assert_eq!(&res, prev, "result/stdout mismatch on {label}");
        } else {
            expected = Some(res);
        }
    }
    expected.expect("at least one backend ran")
}

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    build_and_run_dual_output(dir, entry).0
}

fn check_rejected(dir: &Path, name: &str, src: &str, expected_code_prefix: &str) {
    let entry = write_source(dir, &format!("{name}.zil"), src);
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected `{name}` to be SafeReject, got {:?} with diagnostics: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report
            .diagnostics
            .iter()
            .any(|d| d.code.starts_with(expected_code_prefix)),
        "expected diagnostic starting with `{expected_code_prefix}` for `{name}`, got: {:?}",
        report.diagnostics
    );
}

#[test]
fn per_field_borrow_tracking_struct_package_tuple_and_negatives() {
    let dir = temp_dir("per-field-borrows");
    let pos_src = r#"
struct Pair<@a, @b> {
    first: i32^a,
    second: i32^b,
}

struct Session<@a, @b> {
    bytes: Vec<u8>,
    reader: i32^a,
    writer: i32~b,
}

fn make_session<@a, @b>(reader: i32^a, writer: i32~b) -> Session<@a, @b> {
    var bytes: Vec<u8> = Vec.new();
    let _ = bytes.reserve(4);
    bytes.push(1u8);
    bytes.push(2u8);
    return Session.<@a, @b> {
        bytes: bytes,
        reader: reader,
        writer: writer,
    };
}

fn main() -> i32 {
    // 1. Struct with two independent shared borrows: overwriting `first` releases `x`.
    var x: i32 = 10;
    let y: i32 = 7;
    let z: i32 = 3;
    var p = Pair.<@_, @_> { first: x^, second: y^ };
    p.first = z^;
    // `x` is no longer borrowed by `p`, while `p.second` still borrows `y`.
    x += 5;
    let s1 = p.first.* + p.second.* + x; // 3 + 7 + 15 = 25

    // 2. Struct with owned Vec<u8> + shared & exclusive borrowed fields.
    var a: i32 = 4;
    var b: i32 = 6;
    let c: i32 = 2;
    var s2: i32 = 0;
    if true {
        var sess = make_session(a^, b~);
        sess.reader = c^;
        // `a` is released by overwriting `sess.reader`, while `sess.writer` stays live!
        a += 8;
        sess.writer.* += 3;
        let blen: i32 = if sess.bytes.len() == 2 { 2 } else { 0 };
        s2 = sess.reader.* + a + blen; // 2 + 12 + 2 = 16
    }

    // 3. Tuple of two borrows: overwriting `.0` releases `u` while `.1` stays live.
    var u: i32 = 1;
    let v: i32 = 2;
    let w: i32 = 3;
    var tup = (u^, v^);
    tup.0 = w^;
    u += 4;
    let s3 = tup.0.* + tup.1.* + u; // 3 + 2 + 5 = 10

    // s1 (25) + s2 (16) + b (9) + s3 (10) = 60
    return s1 + s2 + b + s3;
}
"#;
    let entry = write_source(&dir, "pos.zil", pos_src);
    let code = build_and_run_dual(&dir, &entry);
    assert_eq!(code, 60);

    // Negative 1: Dangling borrowed field escape from function (`ReturnsLocalBorrow`).
    check_rejected(
        &dir,
        "neg_dangling_field_escape",
        r#"
struct Pair<@a, @b> {
    first: i32^a,
    second: i32^b,
}

fn bad<@a>(ext: i32^a) -> Pair<@a, @a> {
    let local_val: i32 = 99;
    let p = Pair.<@_, @_> { first: ext, second: local_val^ };
    return p;
}

fn main() -> i32 {
    let x: i32 = 1;
    let _p = bad(x^);
    return 0;
}
"#,
        "E-SAFETY",
    );

    // Negative 2: Overwriting `first` releases `x`, NOT `y` — mutating `y` while `second`
    // still holds `&y` must still be rejected with `LoanConflict`.
    check_rejected(
        &dir,
        "neg_mutate_still_borrowed_second_field",
        r#"
struct Pair<@a, @b> {
    first: i32^a,
    second: i32^b,
}

fn main() -> i32 {
    var x: i32 = 10;
    var y: i32 = 20;
    let z: i32 = 30;
    var p = Pair.<@_, @_> { first: x^, second: y^ };
    p.first = z^;
    y += 1;
    return p.first.* + p.second.*;
}
"#,
        "E-SAFETY",
    );
}

#[test]
fn closure_capture_precision_readonly_var_fnonce_and_negatives() {
    let dir = temp_dir("closure-captures");
    let pos_src = r#"
struct DropCounter {
    delta: i32,
}

impl Drop for DropCounter {
    fn drop(self~) {
        let _ = self.delta;
    }
}

struct Token {
    dc: DropCounter,
    weight: i32,
}

fn consume_bytes(b: Vec<u8>) -> i32 {
    if b.len() == 3 {
        return 3;
    }
    return 0;
}

fn consume_store(s: Vec<Token>) -> i32 {
    if s.len() == 2 {
        return 2;
    }
    return 0;
}

fn consume_token(t: Token) -> i32 {
    return t.weight;
}

fn consume_dc(d: DropCounter) -> i32 {
    return d.delta;
}

fn call_fn<F: Fn^() -> i32>(f: F^) -> i32 {
    return f() + f();
}

fn call_fn_mut<F: Fn~() -> i32>(f: F~) -> i32 {
    let a = f();
    let b = f();
    return a + b;
}

fn call_fn_once<F: Fn() -> i32>(f: F) -> i32 {
    return f();
}

fn main() -> i32 {
    // 1. Read-only capture of `var` outer local: two read-only closures + direct read coexist!
    var count: i32 = 10;
    let r1 = () -> i32 => count + 1;
    let r2 = () -> i32 => count + 2;
    let ro_sum = count + call_fn(r1^) + call_fn(r2^); // 10 + 22 + 24 = 56
    // After read-only closures end (NLL), `count` can be mutated again.
    count += 5;

    // 2. Read-only capture of `var` Vec<u8> via `.len()`.
    var ro_buf: Vec<u8> = Vec.new();
    let _ = ro_buf.reserve(4);
    ro_buf.push(10u8);
    ro_buf.push(20u8);
    let rb = () -> i32 => if ro_buf.len() == 2 { 2 } else { 0 };
    let direct_len: i32 = if ro_buf.len() == 2 { 2 } else { 0 };
    let buf_ro_sum = direct_len + call_fn(rb^); // 2 + 4 = 6

    // 3. FnMut closure mutating a `var` outer local.
    var acc: i32 = 1;
    var mut_c = () -> i32 => {
        acc += 3;
        return acc;
    };
    let mut_sum = call_fn_mut(mut_c~); // 4 + 7 = 11

    // 4. Non-`move` closure consuming an owned `Vec<u8>` (`FnOnce`).
    var owned_buf: Vec<u8> = Vec.new();
    let _ = owned_buf.reserve(4);
    owned_buf.push(1u8);
    owned_buf.push(2u8);
    owned_buf.push(3u8);
    let once_buf = () -> i32 => consume_bytes(owned_buf);
    let once_buf_val = call_fn_once(once_buf); // 3

    // 5. Non-`move` closure consuming an owned `Vec<Token>` (`FnOnce`) with deterministic Drop.
    var owned_store: Vec<Token> = Vec.new();
    let _ = owned_store.reserve(2);
    owned_store.push(Token { dc: DropCounter { delta: 1 }, weight: 7 });
    owned_store.push(Token { dc: DropCounter { delta: 2 }, weight: 8 });
    let once_store = () -> i32 => consume_store(owned_store);
    let once_store_val = call_fn_once(once_store); // 2

    // 6. Nested closure consuming an outer captured owned struct.
    let tok = Token { dc: DropCounter { delta: 3 }, weight: 9 };
    let outer_once = () -> i32 => {
        let inner_once = () -> i32 => consume_token(tok);
        return call_fn_once(inner_once);
    };
    let nested_val = call_fn_once(outer_once); // 9

    // 7. Non-`move` closure consuming `cap.field` (`FnOnce`).
    let tok2 = Token { dc: DropCounter { delta: 4 }, weight: 1 };
    let give_field_once = () -> i32 => consume_dc(tok2.dc);
    let give_field_val = call_fn_once(give_field_once); // 4

    // 56 + 15 + 6 + 11 + 3 + 2 + 9 + 4 = 106
    return ro_sum + count + buf_ro_sum + mut_sum + once_buf_val + once_store_val + nested_val + give_field_val;
}
"#;
    let entry = write_source(&dir, "pos.zil", pos_src);
    let code = build_and_run_dual(&dir, &entry);
    assert_eq!(code, 106);

    // Negative 1: Mutating `var` while read-only closure still borrows it (`LoanConflict`).
    check_rejected(
        &dir,
        "neg_mutate_var_while_ro_closure_live",
        r#"
fn main() -> i32 {
    var x: i32 = 10;
    let c = () -> i32 => x + 1;
    x = 20;
    return c();
}
"#,
        "E-SAFETY",
    );

    // Negative 2: Double-consuming an owned captured local by calling an `FnOnce` closure twice.
    check_rejected(
        &dir,
        "neg_double_call_fnonce_capture",
        r#"
fn consume_bytes(b: Vec<u8>) -> i32 {
    if b.len() == 1 {
        return 1;
    }
    return 0;
}

fn main() -> i32 {
    var buf: Vec<u8> = Vec.new();
    let _ = buf.reserve(2);
    buf.push(1u8);
    let c = () -> i32 => consume_bytes(buf);
    let a = c();
    let b = c();
    return a + b;
}
"#,
        "E-SAFETY",
    );

    // Negative 3: Double-consuming an owned captured local inside the closure body itself.
    check_rejected(
        &dir,
        "neg_double_consume_inside_closure",
        r#"
fn consume_bytes(b: Vec<u8>) -> i32 {
    if b.len() == 1 {
        return 1;
    }
    return 0;
}

fn main() -> i32 {
    var buf: Vec<u8> = Vec.new();
    let _ = buf.reserve(2);
    buf.push(1u8);
    let c = () -> i32 => {
        let a = consume_bytes(buf);
        let b = consume_bytes(buf);
        return a + b;
    };
    return c();
}
"#,
        "E-SAFETY",
    );
}

/// Builds a raw IR module with `struct Pair { a: &i64, b: &i64 }` where:
/// - `x = 1; y = 2; z = 3;`
/// - `r1 = &x; r2 = &y; p = Pair { a: r1, b: r2 };`
/// - `r3 = &z; p.a = r3;` (overwrites field 0, releasing loan on `x` while `p.b` still borrows `y`)
/// - If `mutate_y` is false: mutates `x = 10` (LEGAL — loan on `x` was released!)
/// - If `mutate_y` is true: mutates `y = 20` (ILLEGAL — `p.b` still holds loan on `y`!)
/// - Reads `*p.a + *p.b + x + y` and returns.
fn build_raw_pair_field_overwrite_module(mutate_y: bool) -> Module {
    let sp = Span::new(FileId(0), 0, 0);
    let mut tys = TyTable::new();
    let i64_ty = tys.intern(TyKind::Int(IntTy::I64));
    let ref_i64 = tys.intern(TyKind::Ref {
        region: Region::Static,
        mutability: Mutability::Shared,
        pointee: i64_ty,
    });
    let pair_adt = tys.add_adt(AdtDef {
        name: "Pair".into(),
        kind: AdtKind::Record,
        type_params: 0,
        region_params: 0,
        variants: vec![VariantDef {
            name: "Pair".into(),
            fields: vec![
                FieldDef {
                    name: "a".into(),
                    ty: ref_i64,
                    self_pool_field: None,
                },
                FieldDef {
                    name: "b".into(),
                    ty: ref_i64,
                    self_pool_field: None,
                },
            ],
        }],
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        min_align: None,
    });
    let empty_args = tys.intern_args(GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });
    let pair_ty = tys.intern(TyKind::Adt {
        adt: pair_adt,
        args: empty_args,
    });

    // Locals:
    // 0: x: i64
    // 1: y: i64
    // 2: z: i64
    // 3: r1: &i64
    // 4: r2: &i64
    // 5: p: Pair
    // 6: r3: &i64
    // 7: ra: &i64
    // 8: rb: &i64
    // 9: va: i64
    // 10: vb: i64
    // 11: sum: i64
    let decl = |ty| LocalDecl { ty, name: None };
    let locals = vec![
        decl(i64_ty),
        decl(i64_ty),
        decl(i64_ty),
        decl(ref_i64),
        decl(ref_i64),
        decl(pair_ty),
        decl(ref_i64),
        decl(ref_i64),
        decl(ref_i64),
        decl(i64_ty),
        decl(i64_ty),
        decl(i64_ty),
    ];

    let field_a = Place {
        root: PlaceRoot::Local(Local(5)),
        projections: vec![Projection::Field(FieldRef {
            adt: pair_adt,
            variant: VariantIdx(0),
            field: FieldIdx(0),
            args: empty_args,
        })],
    };
    let field_b = Place {
        root: PlaceRoot::Local(Local(5)),
        projections: vec![Projection::Field(FieldRef {
            adt: pair_adt,
            variant: VariantIdx(0),
            field: FieldIdx(1),
            args: empty_args,
        })],
    };

    let i64_const = |bits: u128| {
        Rvalue::Use(Operand::Const(ConstValue::Int {
            ty: IntTy::I64,
            bits,
        }))
    };

    let mut insts = vec![
        Instruction {
            kind: InstructionKind::StorageLive(Local(0)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(0)),
                value: i64_const(1),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(1)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(1)),
                value: i64_const(2),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(2)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(2)),
                value: i64_const(3),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(3)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(3)),
                value: Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Shared,
                    place: Place::local(Local(0)),
                },
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(4)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(4)),
                value: Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Shared,
                    place: Place::local(Local(1)),
                },
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(5)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(5)),
                value: Rvalue::Aggregate {
                    kind: AggregateKind::Adt {
                        adt: pair_adt,
                        variant: VariantIdx(0),
                        args: empty_args,
                    },
                    operands: vec![
                        Operand::Copy(Place::local(Local(3))),
                        Operand::Copy(Place::local(Local(4))),
                    ],
                },
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(6)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(6)),
                value: Rvalue::Ref {
                    region: Region::Static,
                    mutability: Mutability::Shared,
                    place: Place::local(Local(2)),
                },
            },
            span: sp,
        },
        // Overwrite `p.a = r3`, releasing the loan on `x` while `p.b` still borrows `y`.
        Instruction {
            kind: InstructionKind::Assign {
                dest: field_a.clone(),
                value: Rvalue::Use(Operand::Copy(Place::local(Local(6)))),
            },
            span: sp,
        },
    ];

    // Mutate either `x` (legal!) or `y` (LoanConflict!).
    let mutated_local = if mutate_y { Local(1) } else { Local(0) };
    insts.push(Instruction {
        kind: InstructionKind::Assign {
            dest: Place::local(mutated_local),
            value: i64_const(10),
        },
        span: sp,
    });

    // Keep both `p.a` and `p.b` live past the mutation by reading `*p.a + *p.b`.
    insts.extend([
        Instruction {
            kind: InstructionKind::StorageLive(Local(7)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(7)),
                value: Rvalue::Use(Operand::Copy(field_a)),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(8)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(8)),
                value: Rvalue::Use(Operand::Copy(field_b)),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(9)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(9)),
                value: Rvalue::Use(Operand::Copy(Place {
                    root: PlaceRoot::Local(Local(7)),
                    projections: vec![Projection::Deref],
                })),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(10)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(10)),
                value: Rvalue::Use(Operand::Copy(Place {
                    root: PlaceRoot::Local(Local(8)),
                    projections: vec![Projection::Deref],
                })),
            },
            span: sp,
        },
        Instruction {
            kind: InstructionKind::StorageLive(Local(11)),
            span: sp,
        },
        Instruction {
            kind: InstructionKind::Assign {
                dest: Place::local(Local(11)),
                value: Rvalue::Binary {
                    op: BinOp::Add,
                    lhs: Operand::Copy(Place::local(Local(9))),
                    rhs: Operand::Copy(Place::local(Local(10))),
                },
            },
            span: sp,
        },
    ]);

    let body = Body {
        param_count: 0,
        locals,
        captures: Vec::new(),
        closure: None,
        result: i64_ty,
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![Block {
            instructions: insts,
            terminator: Terminator::Return {
                value: Operand::Copy(Place::local(Local(11))),
            },
            terminator_span: sp,
        }],
    };

    Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![Function {
            name: "main".into(),
            sig: FnSig {
                type_params: 0,
                region_params: 0,
                params: Vec::new(),
                result: i64_ty,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body,
        }],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    }
}

#[test]
fn raw_wire_valid_cert_per_field_borrow_release_and_conflict() {
    // 1. Positive Raw/Wire proof: overwriting field 0 (`p.a`) releases loan on `x`,
    // so mutating `x` while `p.b` still borrows `y` is accepted by Solver AND `zil-check`.
    let pos_mod = build_raw_pair_field_overwrite_module(false);
    let pos_bytes = encode_module(&pos_mod);
    let pos_decoded = decode_module(&pos_bytes).expect("wire roundtrip must decode");
    let pos_cert = zil_solve::solve_module(&pos_decoded, Budget { steps: 200_000 })
        .expect("solver must admit per-field loan release");
    check_module(pos_decoded, &pos_cert, CheckBudget { steps: 200_000 })
        .expect("zil-check must accept valid cert for per-field loan release");

    // 2. Negative Raw/Wire proof: mutating `y` while `p.b` still borrows `y` MUST be
    // rejected by Solver AND by `zil-check` (even with a structurally valid certificate)
    // with exact `ViolationKind::LoanConflict`.
    let neg_mod = build_raw_pair_field_overwrite_module(true);
    let neg_bytes = encode_module(&neg_mod);
    let neg_decoded = decode_module(&neg_bytes).expect("wire roundtrip must decode");
    let solve_errs = zil_solve::solve_module(&neg_decoded, Budget { steps: 200_000 })
        .expect_err("solver must reject mutation of still-borrowed field target y");
    assert!(
        solve_errs.iter().any(|e| matches!(
            e,
            SolveError::Violation {
                violation: Violation {
                    kind: ViolationKind::LoanConflict { .. },
                    ..
                },
                ..
            }
        )),
        "expected LoanConflict from solver, got: {solve_errs:?}"
    );

    let valid_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let check_err = check_module(neg_decoded, &valid_cert, CheckBudget { steps: 200_000 })
        .expect_err("zil-check must reject mutation of still-borrowed field target y");
    assert!(
        matches!(
            check_err.kind,
            CheckErrorKind::Violation(Violation {
                kind: ViolationKind::LoanConflict { .. },
                ..
            })
        ),
        "expected exact ViolationKind::LoanConflict from zil-check, got: {check_err:?}"
    );
}

#[test]
fn u5_closure_fnmut_path_sensitive_refill_safereject_and_native() {
    let dir = temp_dir("fnmut-refill");

    // 1. Negative: assignment occurs BEFORE `give` — field is left uninitialized on exit,
    // so closure MUST be classified as FnOnce and rejected when passed to `FnMut`.
    check_rejected(
        &dir,
        "assign_before_give_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn call_twice<F: Fn~() -> i64>(f: F~) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 1 } };
    var f = move () -> i64 => {
        h.item = Token { id: 2 };
        let old = h.item;
        return old.id;
    };
    let total = call_twice(f~);
    return i32(total);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 2. Negative: move and refill assignment are in mutually exclusive branches —
    // one path exits with `h.item` uninitialized, so MUST NOT be classified as FnMut.
    check_rejected(
        &dir,
        "exclusive_branch_give_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn call_twice<F: Fn~(bool) -> i64>(f: F~) -> i64 {
    return f(true) + f(false);
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 1 } };
    var f = move (flag: bool) -> i64 => {
        if flag {
            let old = h.item;
            return old.id;
        } else {
            h.item = Token { id: 2 };
            return 0;
        }
    };
    let total = call_twice(f~);
    return i32(total);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 3. Negative: move followed by conditional early `return` before refill —
    // early exit leaves `h.item` uninitialized, so MUST NOT be classified as FnMut.
    check_rejected(
        &dir,
        "early_return_before_refill_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn call_twice<F: Fn~(bool) -> i64>(f: F~) -> i64 {
    return f(true) + f(false);
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 1 } };
    var f = move (flag: bool) -> i64 => {
        let old = h.item;
        if flag {
            return old.id;
        }
        h.item = Token { id: 2 };
        return old.id + 10;
    };
    let total = call_twice(f~);
    return i32(total);
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 4. Negative: move followed by `!` early exit before refill —
    // error exit leaves `h.item` uninitialized, so MUST NOT be classified as FnMut.
    check_rejected(
        &dir,
        "try_early_exit_before_refill_not_fnmut",
        r#"
enum Fail {
    Boom,
}
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn maybe_fail(flag: bool) -> i64!Fail {
    if flag {
        return .err(Fail.Boom);
    }
    return 5;
}

fn call_twice<F: Fn~(bool) -> i64!Fail>(f: F~) -> i64 {
    let _ = f(true);
    let _ = f(false);
    return 0;
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 1 } };
    var f = move (flag: bool) -> i64!Fail => {
        let old = h.item;
        let v = maybe_fail(flag)!;
        h.item = Token { id: 2 };
        return old.id + v;
    };
    let _ = call_twice(f~);
    return 0;
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 5. Positive: move followed by refill on ALL branches is validly FnMut,
    // runs across Clang O0/O2 + LLVM C-API O0/O2 with exact Drop execution.
    let pos_src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Token {
    tag: i32,
    val: i64,
}
impl Drop for Token {
    fn drop(self~) {
        trust { putchar(self.tag); }
    }
}
struct Holder {
    item: Token,
}

fn run_twice<F: Fn~(bool) -> i64>(f: F~) -> i64 {
    let a = f(true);
    let b = f(false);
    return a + b;
}

fn main() -> i32 {
    var h = Holder { item: Token { tag: 65, val: 10 } };
    var f = move (flag: bool) -> i64 => {
        let old = h.item;
        let v = old.val;
        if flag {
            h.item = Token { tag: 66, val: 20 };
        } else {
            h.item = Token { tag: 67, val: 30 };
        }
        return v;
    };
    let sum = run_twice(f~);
    if sum != 30 { return 1; }
    return 0;
}
"#;
    let entry = write_source(&dir, "all_paths_refill_fnmut.zil", pos_src);
    let (code, stdout) = build_and_run_dual_output(&dir, &entry);
    assert_eq!(code, 0);
    assert_eq!(
        stdout, "ABC",
        "expected exact 3-token Drop sequence ABC across all 4 backend/opt configs"
    );
}

#[test]
fn raw_wire_valid_cert_forged_fnmut_uninit_capture_rejected() {
    use zil_ir::body::{BlockId, ClosureDef, ClosureId, ClosureKind};

    let sp = Span::new(FileId(0), 0, 1);
    let mut tys = TyTable::new();
    let i64_ty = tys.intern(TyKind::Int(IntTy::I64));
    let bool_ty = tys.intern(TyKind::Bool);
    let empty_args = tys.intern_args(GenericArgs {
        tys: Vec::new(),
        regions: Vec::new(),
    });
    let vec_i64 = tys.intern(TyKind::Opaque(zil_ir::body::OpaqueTy::Vec {
        element: i64_ty,
    }));
    let tok_adt = tys.add_adt(AdtDef {
        name: "Tok".into(),
        type_params: 0,
        region_params: 0,
        kind: AdtKind::Record,
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        variants: vec![VariantDef {
            name: "Tok".into(),
            fields: vec![FieldDef {
                name: "v".into(),
                ty: vec_i64,
                self_pool_field: None,
            }],
        }],
        min_align: None,
    });
    let tok_ty = tys.intern(TyKind::Adt {
        adt: tok_adt,
        args: empty_args,
    });
    let holder_adt = tys.add_adt(AdtDef {
        name: "Holder".into(),
        type_params: 0,
        region_params: 0,
        kind: AdtKind::Record,
        user_drop: false,
        is_linear: false,
        not_send: false,
        not_share: false,
        scope_addr: None,
        variants: vec![VariantDef {
            name: "Holder".into(),
            fields: vec![FieldDef {
                name: "item".into(),
                ty: tok_ty,
                self_pool_field: None,
            }],
        }],
        min_align: None,
    });
    let holder_ty = tys.intern(TyKind::Adt {
        adt: holder_adt,
        args: empty_args,
    });
    let closure_id: ClosureId = tys.add_closure(ClosureDef {
        type_params: 0,
        kind: ClosureKind::FnMut,
        captures: vec![holder_ty],
        params: vec![bool_ty],
        result: i64_ty,
    });

    // Forged FnMut closure body:
    //   bb0: Switch(flag) -> bb1 (moves cap0.item, drops it, returns WITHOUT refilling!)
    //                     -> bb2 (returns 0 with cap0 intact)
    let cap_item = Place {
        root: PlaceRoot::Capture(0),
        projections: vec![Projection::Field(FieldRef {
            adt: holder_adt,
            args: empty_args,
            variant: VariantIdx(0),
            field: FieldIdx(0),
        })],
    };
    let locals = vec![
        LocalDecl {
            ty: bool_ty,
            name: Some("flag".into()),
        },
        LocalDecl {
            ty: tok_ty,
            name: Some("tmp".into()),
        },
    ];
    let body = Body {
        locals,
        param_count: 1,
        result: i64_ty,
        captures: vec![holder_ty],
        closure: Some(closure_id),
        param_env: ParamEnv::default(),
        drop_flags: Vec::new(),
        blocks: vec![
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Switch {
                    discr: Operand::Copy(Place::local(Local(0))),
                    arms: vec![(1, BlockId(1))],
                    otherwise: BlockId(2),
                },
                terminator_span: sp,
            },
            Block {
                instructions: vec![
                    Instruction {
                        kind: InstructionKind::StorageLive(Local(1)),
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::Assign {
                            dest: Place::local(Local(1)),
                            value: Rvalue::Use(Operand::Move(cap_item)),
                        },
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::Drop {
                            place: Place::local(Local(1)),
                        },
                        span: sp,
                    },
                    Instruction {
                        kind: InstructionKind::StorageDead(Local(1)),
                        span: sp,
                    },
                ],
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Int {
                        ty: IntTy::I64,
                        bits: 1,
                    }),
                },
                terminator_span: sp,
            },
            Block {
                instructions: Vec::new(),
                terminator: Terminator::Return {
                    value: Operand::Const(ConstValue::Int {
                        ty: IntTy::I64,
                        bits: 0,
                    }),
                },
                terminator_span: sp,
            },
        ],
    };

    let module = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys,
        functions: vec![Function {
            name: "forged_fnmut".into(),
            sig: FnSig {
                type_params: 0,
                region_params: 0,
                params: vec![bool_ty],
                result: i64_ty,
                role: FnRole::Normal,
                resume_mode: ResumeMode::Local,
                state_contracts: Vec::new(),
            },
            body,
        }],
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };

    let bytes = encode_module(&module);
    let decoded = decode_module(&bytes).expect("wire roundtrip must decode");
    let solve_errs = zil_solve::solve_module(&decoded, Budget { steps: 200_000 })
        .expect_err("solver must reject forged FnMut returning with unrefilled capture field");
    assert!(
        solve_errs.iter().any(|e| matches!(
            e,
            SolveError::Violation {
                violation: Violation {
                    kind: ViolationKind::UseOfUninit { .. }
                        | ViolationKind::UseOfMaybeUninit { .. },
                    ..
                },
                ..
            }
        )),
        "expected UseOfUninit/UseOfMaybeUninit from solver, got: {solve_errs:?}"
    );

    let valid_cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };
    let check_err = check_module(decoded, &valid_cert, CheckBudget { steps: 200_000 })
        .expect_err("zil-check must reject forged FnMut returning with unrefilled capture field");
    assert!(
        matches!(
            check_err.kind,
            CheckErrorKind::Violation(Violation {
                kind: ViolationKind::UseOfUninit { .. } | ViolationKind::UseOfMaybeUninit { .. },
                ..
            })
        ),
        "expected exact UseOfUninit/UseOfMaybeUninit from zil-check, got: {check_err:?}"
    );
}

#[test]
fn u5_match_pattern_implicit_move_three_layer_closure_audit() {
    use zil_ir::body::ClosureKind;

    let dir = temp_dir("match-pattern-move");

    // 1. Negative (Typeck): `match` pattern moves non-Copy capture field without refill.
    // Must be classified as FnOnce and rejected when passed to `FnMut` or `Fn`.
    check_rejected(
        &dir,
        "match_move_no_refill_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
enum Slot {
    Some(Token),
    None,
}
struct Holder { slot: Slot, }

fn call_mut<F: Fn~() -> i64>(f: F~) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = Holder { slot: Slot.Some(Token { id: 7 }) };
    var f = move () -> i64 => {
        h.slot match {
            Slot.Some(tok) => { return tok.id; }
            Slot.None() => { return 0; }
        }
    };
    return i32(call_mut(f~));
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    check_rejected(
        &dir,
        "match_move_no_refill_not_fn",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
enum Slot {
    Some(Token),
    None,
}
struct Holder { slot: Slot, }

fn call_fn<F: Fn^() -> i64>(f: F^) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = Holder { slot: Slot.Some(Token { id: 7 }) };
    let f = move () -> i64 => {
        h.slot match {
            Slot.Some(tok) => { return tok.id; }
            Slot.None() => { return 0; }
        }
    };
    return i32(call_fn(f^));
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 1b. Three-layer (Typeck -> MIR -> Wire/Solver/zil-check) cross-check on the
    // exact same closure when invoked as FnOnce:
    //   - Typeck/MIR: ClosureDef.kind == FnOnce AND MIR contains Operand::Move from Capture(0)
    //   - Wire + Solver + zil-check: accepted as FnOnce
    //   - Forged FnMut mutation on the lowered MIR: rejected by BOTH Solver and zil-check
    //     (with valid cert) with exact UseOfUninit / UseOfMaybeUninit.
    let fnonce_src = r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
enum Slot {
    Some(Token),
    None,
}
struct Holder { slot: Slot, }

fn call_once<F: Fn() -> i64>(f: F) -> i64 {
    return f();
}

fn main() -> i32 {
    var h = Holder { slot: Slot.Some(Token { id: 7 }) };
    let f = move () -> i64 => {
        h.slot match {
            Slot.Some(tok) => { return tok.id; }
            Slot.None() => { return 0; }
        }
    };
    return i32(call_once(f));
}
"#;
    let lowered = zil_typeck::lower_source("match_move_fnonce.zil", fnonce_src)
        .expect("FnOnce match-move closure must lower cleanly");
    let closure_fn_idx = lowered
        .module
        .functions
        .iter()
        .position(|f| f.body.closure.is_some())
        .expect("lowered module must contain closure body");
    let closure_id = lowered.module.functions[closure_fn_idx]
        .body
        .closure
        .expect("closure id");
    assert_eq!(
        lowered
            .module
            .tys
            .closure(closure_id)
            .expect("closure def")
            .kind,
        ClosureKind::FnOnce,
        "MIR ClosureDef must be classified as FnOnce when match pattern moves capture field"
    );
    let has_capture_move = lowered.module.functions[closure_fn_idx]
        .body
        .blocks
        .iter()
        .any(|b| {
            b.instructions.iter().any(|inst| {
                matches!(
                    &inst.kind,
                    InstructionKind::Assign {
                        value: Rvalue::Use(Operand::Move(p)),
                        ..
                    } if matches!(p.root, PlaceRoot::Capture(0))
                )
            })
        });
    assert!(
        has_capture_move,
        "MIR must contain Operand::Move from PlaceRoot::Capture(0) for match pattern binding"
    );

    // Wire + Solver + zil-check accept the legitimate FnOnce module.
    let ok_bytes = encode_module(&lowered.module);
    let ok_decoded = decode_module(&ok_bytes).expect("wire decode FnOnce");
    let ok_cert = zil_solve::solve_module(&ok_decoded, Budget { steps: 200_000 })
        .expect("solver must accept FnOnce match-move module");
    check_module(ok_decoded, &ok_cert, CheckBudget { steps: 200_000 })
        .expect("zil-check must accept FnOnce match-move module");

    // 1c. Forging the lowered MIR's ClosureDef from FnOnce -> FnMut MUST be rejected
    // by BOTH Solver and independent zil-check (with a structurally valid certificate
    // covering `Token::drop` and the closure body), proving defense-in-depth between
    // Typeck classification and CFG verification.
    let mut forged_mod = lowered.module;
    let forged_cid = forged_mod.tys.add_closure(zil_ir::body::ClosureDef {
        type_params: 0,
        kind: ClosureKind::FnMut,
        captures: forged_mod.functions[closure_fn_idx].body.captures.clone(),
        params: forged_mod.functions[closure_fn_idx].sig.params.clone(),
        result: forged_mod.functions[closure_fn_idx].sig.result,
    });
    let mut forged_closure_fn = forged_mod.functions[closure_fn_idx].clone();
    forged_closure_fn.body.closure = Some(forged_cid);
    let mut keep_fns: Vec<Function> = forged_mod
        .functions
        .into_iter()
        .filter(|f| matches!(f.sig.role, FnRole::Drop(_)))
        .collect();
    keep_fns.push(forged_closure_fn);
    let forged_cert = Certificate {
        functions: (0..keep_fns.len())
            .map(|i| FunctionCertificate {
                function: FnId(i as u32),
                invariants: Vec::new(),
                arith_certs: Vec::new(),
            })
            .collect(),
    };
    let forged_only = Module {
        target: zil_ir::body::ModuleTargetHeader::default(),
        tys: forged_mod.tys,
        functions: keep_fns,
        foreigns: Vec::new(),
        statics: Vec::new(),
        dyn_impls: Vec::new(),
    };
    let forged_bytes = encode_module(&forged_only);
    let forged_decoded = decode_module(&forged_bytes).expect("wire decode forged FnMut");
    let forged_solve_errs = zil_solve::solve_module(&forged_decoded, Budget { steps: 200_000 })
        .expect_err("solver must reject lowered match-move closure forged as FnMut");
    assert!(
        forged_solve_errs.iter().any(|e| matches!(
            e,
            SolveError::Violation {
                violation: Violation {
                    kind: ViolationKind::UseOfUninit { .. }
                        | ViolationKind::UseOfMaybeUninit { .. },
                    ..
                },
                ..
            }
        )),
        "expected UseOfUninit/UseOfMaybeUninit from solver, got: {forged_solve_errs:?}"
    );
    let forged_check_err =
        check_module(forged_decoded, &forged_cert, CheckBudget { steps: 200_000 })
            .expect_err("zil-check must reject lowered match-move closure forged as FnMut");
    assert!(
        matches!(
            forged_check_err.kind,
            CheckErrorKind::Violation(Violation {
                kind: ViolationKind::UseOfUninit { .. } | ViolationKind::UseOfMaybeUninit { .. },
                ..
            })
        ),
        "expected exact UseOfUninit/UseOfMaybeUninit from zil-check, got: {forged_check_err:?}"
    );

    // 2. Negative (Typeck): `match` pattern moves capture field and refills only ONE branch.
    // Must NOT be classified as FnMut.
    check_rejected(
        &dir,
        "match_move_partial_refill_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
enum Slot {
    Some(Token),
    None,
}
struct Holder { slot: Slot, }

fn call_mut<F: Fn~(bool) -> i64>(f: F~) -> i64 {
    return f(true) + f(false);
}

fn main() -> i32 {
    var h = Holder { slot: Slot.Some(Token { id: 7 }) };
    var f = move (refill: bool) -> i64 => {
        h.slot match {
            Slot.Some(tok) => {
                let v = tok.id;
                if refill {
                    h.slot = Slot.None();
                }
                return v;
            }
            Slot.None() => {
                return 0;
            }
        }
    };
    return i32(call_mut(f~));
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 3. Positive: `match` pattern destructuring moves capture field `h.item` and refills
    // it on ALL paths -> validly FnMut, runs twice across Clang O0/O2 + LLVM C-API O0/O2
    // with exact Drop sequence "ABC".
    let refill_pos_src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Token {
    tag: i32,
    val: i64,
}
impl Drop for Token {
    fn drop(self~) {
        trust { putchar(self.tag); }
    }
}
struct Holder {
    item: Token,
}

fn call_twice<F: Fn~(bool) -> i64>(f: F~) -> i64 {
    let a = f(true);
    let b = f(false);
    return a + b;
}

fn main() -> i32 {
    var h = Holder { item: Token { tag: 65, val: 10 } };
    var f = move (first: bool) -> i64 => {
        h match {
            Holder { item: tok } => {
                let v = tok.val;
                if first {
                    h.item = Token { tag: 66, val: 20 };
                } else {
                    h.item = Token { tag: 67, val: 30 };
                }
                return v;
            }
        }
    };
    let sum = call_twice(f~);
    if sum != 30 { return 1; }
    return 0;
}
"#;
    let refill_entry = write_source(&dir, "match_move_all_refill_fnmut.zil", refill_pos_src);
    let (code, stdout) = build_and_run_dual_output(&dir, &refill_entry);
    assert_eq!(code, 0);
    assert_eq!(
        stdout, "ABC",
        "expected exact 3-token Drop sequence ABC on match-move all-path refill FnMut"
    );

    // 4. Positive: `match` with borrow binding borrows without moving -> valid `Fn`.
    let ref_pat_src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Token {
    tag: i32,
    val: i64,
}
impl Drop for Token {
    fn drop(self~) {
        trust { putchar(self.tag); }
    }
}
enum Slot {
    Some(Token),
    None,
}
struct Holder {
    slot: Slot,
}

fn call_fn_twice<F: Fn^() -> i64>(f: F^) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    let h = Holder { slot: Slot.Some(Token { tag: 65, val: 21 }) };
    let f = move () -> i64 => {
        h.slot match {
            Slot.Some(tok^) => { return tok.val; }
            Slot.None() => { return 0; }
        }
    };
    let sum = call_fn_twice(f^);
    if sum != 42 { return 1; }
    return 0;
}
"#;
    let ref_entry = write_source(&dir, "match_ref_binding_fn.zil", ref_pat_src);
    let (ref_code, ref_stdout) = build_and_run_dual_output(&dir, &ref_entry);
    assert_eq!(ref_code, 0);
    assert_eq!(
        ref_stdout, "A",
        "ref-binding match must not move or double-drop Token"
    );
}

#[test]
fn u5_loop_break_refill_after_loop_fnmut_native() {
    let dir = temp_dir("loop-break-refill");

    // 1. Positive (P1 precision): move `h.item` before `break` inside a loop,
    // refilled immediately after the loop exits -> validly FnMut with exact Drop stdout "ABC".
    let pos_src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Token {
    tag: i32,
    val: i64,
}
impl Drop for Token {
    fn drop(self~) {
        trust { putchar(self.tag); }
    }
}
struct Holder {
    item: Token,
}

fn run_twice<F: Fn~(i32) -> i64>(f: F~) -> i64 {
    let a = f(66);
    let b = f(67);
    return a + b;
}

fn main() -> i32 {
    var h = Holder { item: Token { tag: 65, val: 10 } };
    var f = move (next_tag: i32) -> i64 => {
        var extracted: i64 = 0;
        var i: i64 = 0;
        while i < 1 {
            let old = h.item;
            extracted = old.val;
            break;
        }
        h.item = Token { tag: next_tag, val: 20 };
        return extracted;
    };
    let sum = run_twice(f~);
    if sum != 30 { return 1; }
    return 0;
}
"#;
    let pos_entry = write_source(&dir, "break_then_refill_fnmut.zil", pos_src);
    let (code, stdout) = build_and_run_dual_output(&dir, &pos_entry);
    assert_eq!(code, 0);
    assert_eq!(
        stdout, "ABC",
        "loop break-then-refill FnMut must execute exact 3-token Drop sequence ABC"
    );

    // 2. Negative: move `h.item` before `break` WITHOUT post-loop refill -> MUST NOT be FnMut.
    check_rejected(
        &dir,
        "break_without_refill_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn run_twice<F: Fn~() -> i64>(f: F~) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 1 } };
    var f = move () -> i64 => {
        var extracted: i64 = 0;
        var i: i64 = 0;
        while i < 1 {
            let old = h.item;
            extracted = old.id;
            break;
        }
        return extracted;
    };
    return i32(run_twice(f~));
}
"#,
        "E-GENERIC-ARGUMENT",
    );
}

#[test]
fn u5_let_destructuring_closure_capture_regression() {
    let dir = temp_dir("let-destructure-cap");

    // 1. Negative: `let` destructuring moves a non-Copy capture field without refilling ->
    // classified as FnOnce, rejected when passed to FnMut.
    check_rejected(
        &dir,
        "let_destructure_unrefilled_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct Holder { item: Token, }

fn run_twice<F: Fn~() -> i64>(f: F~) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = Holder { item: Token { id: 7 } };
    var f = move () -> i64 => {
        let Holder { item: tok } = h;
        return tok.id;
    };
    return i32(run_twice(f~));
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 2. Negative: `let` destructuring moves TWO non-Copy capture fields and refills only ONE ->
    // second field remains uninitialized, so MUST NOT be classified as FnMut.
    check_rejected(
        &dir,
        "let_destructure_partial_field_refill_not_fnmut",
        r#"
struct Token { id: i64, }
impl Drop for Token {
    fn drop(self~) { let _ = self.id; }
}
struct PairHolder {
    first: Token,
    second: Token,
}

fn run_twice<F: Fn~() -> i64>(f: F~) -> i64 {
    return f() + f();
}

fn main() -> i32 {
    var h = PairHolder { first: Token { id: 1 }, second: Token { id: 2 } };
    var f = move () -> i64 => {
        let PairHolder { first: a, second: b } = h;
        let v = a.id + b.id;
        h.first = Token { id: 3 };
        return v;
    };
    return i32(run_twice(f~));
}
"#,
        "E-GENERIC-ARGUMENT",
    );

    // 3. Positive: `let` destructuring moves a non-Copy capture field and refills it on ALL paths ->
    // validly FnMut across Clang O0/O2 + LLVM C-API O0/O2 with exact Drop sequence "ABC".
    let pos_src = r#"
extern "C" fn putchar(c: i32) -> i32;

struct Token {
    tag: i32,
    val: i64,
}
impl Drop for Token {
    fn drop(self~) {
        trust { putchar(self.tag); }
    }
}
struct Holder {
    item: Token,
}

fn run_twice<F: Fn~(i32) -> i64>(f: F~) -> i64 {
    let a = f(66);
    let b = f(67);
    return a + b;
}

fn main() -> i32 {
    var h = Holder { item: Token { tag: 65, val: 10 } };
    var f = move (next_tag: i32) -> i64 => {
        let Holder { item: tok } = h;
        let v = tok.val;
        h.item = Token { tag: next_tag, val: 20 };
        return v;
    };
    let sum = run_twice(f~);
    if sum != 30 { return 1; }
    return 0;
}
"#;
    let pos_entry = write_source(&dir, "let_destructure_all_refill_fnmut.zil", pos_src);
    let (code, stdout) = build_and_run_dual_output(&dir, &pos_entry);
    assert_eq!(code, 0);
    assert_eq!(
        stdout, "ABC",
        "let-destructuring all-path refill FnMut must execute exact 3-token Drop sequence ABC"
    );
}
