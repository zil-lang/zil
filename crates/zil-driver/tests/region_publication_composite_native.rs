//! Native integration and soundness regression tests for first-class region
//! publication with composite containers, duplicate shared external borrows,
//! generic region helpers, compact (`u32`/`u16`) region containers, owner
//! movement, O(1) nested merge commits, and cyclic CFG construction.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-pub-comp-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn backend_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
    let mut configs = vec![
        ("clang-o0", NativeBackend::Clang, Optimization::O0),
        ("clang-o2", NativeBackend::Clang, Optimization::O2),
    ];
    if cfg!(feature = "llvm-api") {
        configs.push(("llvmapi-o0", NativeBackend::LlvmApi, Optimization::O0));
        configs.push(("llvmapi-o2", NativeBackend::LlvmApi, Optimization::O2));
    }
    configs
}

fn run_dual_native(dir: &Path, label: &str, src: &str, expected_exit: i32) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    if !src.contains("import std.") {
        let lowered = zil_typeck::lower_source(&format!("{label}.zil"), src)
            .unwrap_or_else(|d| panic!("lower_source failed for {label}: {d:?}"));
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .unwrap_or_else(|e| panic!("solve failed for {label}: {e:?}"));
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .unwrap_or_else(|e| panic!("check failed for {label}: {e:?}"));
        let ir = zil_backend_llvm::emit_verified_body(&verified, true)
            .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
        zil_backend_llvm::build_structured_module(
            &ir,
            &zil_base::TargetProfile::host_llvm().triple,
            "test-fp",
        )
        .unwrap_or_else(|e| panic!("build_structured_module failed for {label}: {e:?}"));
    }

    for (cfg_label, backend, opt) in backend_configs() {
        let exe = dir.join(format!(
            "{label}_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut session = CompilationSession::new();
        let opts = CompileOptions {
            stop_after: Stage::Build,
            optimization: opt,
            backend,
            output: Some(exe.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let status = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label})"
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: Option<&str>) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");
    let mut session = CompilationSession::new();
    let opts = CompileOptions {
        stop_after: Stage::Verify,
        ..CompileOptions::default()
    };
    let report = session.compile_path(&entry, &opts);
    assert_eq!(
        report.status,
        ResultCategory::SafeReject,
        "expected SafeReject for {label}, got {:?}: {:?}",
        report.status,
        report.diagnostics
    );
    assert!(
        report.diagnostics.iter().all(|d| d.phase != Phase::Parse),
        "negative test {label} failed at Parse instead of semantic/verify phase: {:?}",
        report.diagnostics
    );
    if let Some(needle) = expected_needle {
        let joined = report
            .diagnostics
            .iter()
            .map(|d| format!("{}: {}", d.code, d.message))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.to_lowercase().contains(&needle.to_lowercase()),
            "expected diagnostic containing `{needle}` for {label}, got:\n{joined}"
        );
    }
}

// =========================================================================
// Positive dual-backend native tests
// =========================================================================

#[test]
fn duplicate_shared_external_ref_in_composite_vec_rows() {
    let dir = temp_dir("dup-shared-rows");
    let src = r#"
struct Block {
    id: i32,
    next: Block@?,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    let x: i32 = 30;
    let y: i32 = 7;
    var u = Unit { entry: Option.None };
    let rows = lane: @u {
        let a = (Block { id: 10, next: Option.None })@;
        let b = (Block { id: 20, next: Option.Some(a) })@;
        a.next = Option.Some(b);
        let rx1: i32^ = x^;
        let rx2: i32^ = x^;
        var v: Vec<(Block@lane, i32^)> = Vec.new();
        v.push((a, x^));
        v.push((b, rx1));
        v.push((a, rx2));
        v.push((b, y^));
        v
    };
    let r0 = rows.at(0).*;
    let r1 = rows.at(1).*;
    let r2 = rows.at(2).*;
    let r3 = rows.at(3).*;
    var back_id: i32 = 0;
    r0.0.next match {
        Option.Some(n) => { back_id = n.id; }
        Option.None() => { back_id = 0; }
    };
    // 10 + 30 + 20 + 30 + 10 + 30 + 20 + 7 + 20 = 177
    return r0.0.id + r0.1.* + r1.0.id + r1.1.* + r2.0.id + r2.1.* + r3.0.id + r3.1.* + back_id;
}
"#;
    run_dual_native(&dir, "dup_shared_rows", src, 177);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn generic_region_helper_returning_vec_in_merge_lane() {
    let dir = temp_dir("generic-helper-vec");
    let src = r#"
struct Block {
    id: i32,
    next: Block@?,
}

struct @Unit {
    entry: Block@?,
}

fn build_cycle<@r>(a_id: i32, b_id: i32) -> Vec<Block@r> {
    let a = (Block { id: a_id, next: Option.None })@r;
    let b = (Block { id: b_id, next: Option.Some(a) })@r;
    a.next = Option.Some(b);
    var v: Vec<Block@r> = Vec.new();
    v.push(a);
    v.push(b);
    return v;
}

fn main() -> i32 {
    var u = Unit { entry: Option.None };
    let blocks = lane: @u {
        let v: Vec<Block@lane> = build_cycle(13, 29);
        v
    };
    let first = blocks.at(0).*;
    let second = blocks.at(1).*;
    u.entry = Option.Some(first);
    var via_cycle: i32 = 0;
    first.next match {
        Option.Some(n) => { via_cycle = n.id; }
        Option.None() => { via_cycle = 0; }
    };
    if via_cycle == second.id {
        return first.id + second.id;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "generic_helper_vec", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compact_u32_and_u16_vec_mixed_tuple_and_dup_shared_rows() {
    let dir = temp_dir("compact-vec-mixed");
    let src = r#"
struct Block {
    id: i32,
    next: Block@?,
}

struct @Unit32: u32 {
    entry: Block@?,
}

struct @Unit16: u16 {
    entry: Block@?,
}

fn main() -> i32 {
    let tag: i32 = 15;
    let buf: [u8; 4] = [3u8, 5u8, 7u8, 11u8];
    let slice: [u8]^ = buf[0..4]^;

    var u32_arena = Unit32 { entry: Option.None };
    let rows32 = lane32: @u32_arena {
        let a = (Block { id: 10, next: Option.None })@;
        let b = (Block { id: 12, next: Option.Some(a) })@;
        a.next = Option.Some(b);
        var v: Vec<(Block@lane32, i32^)> = Vec.new();
        v.push((a, tag^));
        v.push((b, tag^));
        v
    };

    var u16_arena = Unit16 { entry: Option.None };
    let batch16 = lane16: @u16_arena {
        let c = (Block { id: 20, next: Option.None })@;
        var v: Vec<Block@lane16> = Vec.new();
        v.push(c);
        (v, slice)
    };

    let s32 = rows32.at(0).*.0.id + rows32.at(0).*.1.* + rows32.at(1).*.0.id + rows32.at(1).*.1.*;
    let s16 = batch16.0.at(0).*.id + i32(batch16.1[0]) + i32(batch16.1[3]);
    // s32 = 10 + 15 + 12 + 15 = 52; s16 = 20 + 3 + 11 = 34; total = 86
    return s32 + s16;
}
"#;
    run_dual_native(&dir, "compact_vec_mixed", src, 86);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn owner_move_before_composite_batch_and_handle_copy() {
    let dir = temp_dir("owner-move-batch");
    let src = r#"
struct Block {
    id: i32,
    next: Block@?,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    let buf: [u8; 3] = [10u8, 20u8, 30u8];
    let slice: [u8]^ = buf[0..3]^;
    var u = Unit { entry: Option.None };
    var u2: Unit? = Option.None;
    let batch = lane: @u {
        let a = (Block { id: 17, next: Option.None })@;
        let b = (Block { id: 25, next: Option.Some(a) })@;
        a.next = Option.Some(b);
        var v: Vec<Block@lane> = Vec.new();
        v.push(a);
        v.push(b);
        (v, slice)
    };
    let h0: Block@u = batch.0.at(0).*;
    let h1: Block@u = batch.0.at(1).*;
    u.entry = Option.Some(h0);
    // u2 was declared before batch, so moving u -> u2 preserves drop order:
    // batch drops first, then u2 drops the region.
    u2 = Option.Some(u);
    let h_after = batch.0.at(1).*;
    // 17 + 25 + 25 + 30 = 97
    return h0.id + h1.id + h_after.id + i32(batch.1[2]);
}
"#;
    run_dual_native(&dir, "owner_move_batch", src, 97);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn o1_merge_commit_deep_nested_and_multi_segment_lifo_dtors() {
    let dir = temp_dir("o1-merge-lifo");
    let src = r#"
struct Tracked {
    id: i32,
    log: i32~&,
}

impl Drop for Tracked {
    fn drop(self: Self~) {
        trust {
            let prev = self.log.*;
            self.log.* = prev * 10 + self.id;
        }
    }
}

struct Pad64 {
    a: i64, b: i64, c: i64, d: i64,
    e: i64, f: i64, g: i64, h: i64,
}

struct @Arena {
    head: Tracked@?,
}

impl !Send for Arena {}
impl !Share for Arena {}

fn run_case() -> i32 {
    var log: i32 = 0;
    let lp: i32~& = log.~&;
    {
        var a = Arena { head: Option.None };
        // Case 1: commit nested non-empty multi-segment lane into empty outer lane, then into empty parent.
        let p1 = outer1: @a {
            let inner = @outer1 {
                let x1 = (Tracked { id: 1, log: lp })@;
                var i: i32 = 0;
                while i < 160 {
                    let _ = (Pad64 { a: 0, b: 0, c: 0, d: 0, e: 0, f: 0, g: 0, h: 0 })@;
                    i = i + 1;
                }
                let x2 = (Tracked { id: 2, log: lp })@;
                (x1, x2)
            };
            let x3 = (Tracked { id: 3, log: lp })@;
            (inner.0, x3)
        };
        // Case 2: commit non-empty multi-segment lane into now non-empty parent.
        let p2 = outer2: @a {
            let x4 = (Tracked { id: 4, log: lp })@;
            var j: i32 = 0;
            while j < 160 {
                let _ = (Pad64 { a: 1, b: 1, c: 1, d: 1, e: 1, f: 1, g: 1, h: 1 })@;
                j = j + 1;
            }
            let x5 = (Tracked { id: 5, log: lp })@;
            (x4, x5)
        };
        a.head = Option.Some(p1.0);
        let _ = p2.1.id;
    }
    // Allocation order: 1, 2, 3, 4, 5 -> strict LIFO drop order: 54321
    if log == 54321 {
        return 42;
    }
    return 1;
}

fn main() -> i32 {
    return run_case();
}
"#;
    run_dual_native(&dir, "o1_merge_lifo", src, 42);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn realistic_cyclic_cfg_builder_with_worklist_spans_and_rollback() {
    let dir = temp_dir("cyclic-cfg-e2e");
    let src = r#"
struct CfgBlock {
    id: i32,
    weight: i32,
    succ0: CfgBlock@?,
    succ1: CfgBlock@?,
}

struct @CfgArena: u32 {
    entry: CfgBlock@?,
}

fn wire_loop<@r>(hdr: CfgBlock@r, body: CfgBlock@r, latch: CfgBlock@r, exit: CfgBlock@r) {
    hdr.succ0 = Option.Some(body);
    hdr.succ1 = Option.Some(exit);
    body.succ0 = Option.Some(latch);
    latch.succ0 = Option.Some(hdr);
    latch.succ1 = Option.Some(exit);
}

fn parse_fail() -> i32!i32 {
    return .err(7);
}

fn try_stage_bad(arena: CfgArena~) -> i32!i32 {
    let bad = @arena {
        let tmp = (CfgBlock { id: 99, weight: 100, succ0: Option.None, succ1: Option.None })@;
        let _ = parse_fail()!;
        tmp
    };
    return .ok(bad.id);
}

fn main() -> i32 {
    let src_bytes: [u8; 8] = [1u8, 2u8, 3u8, 4u8, 5u8, 6u8, 7u8, 8u8];
    let header_span: [u8]^ = src_bytes[0..4]^;
    let body_span: [u8]^ = src_bytes[4..8]^;

    var cfg = CfgArena { entry: Option.None };
    let published = lane: @cfg {
        let entry = (CfgBlock { id: 1, weight: 2, succ0: Option.None, succ1: Option.None })@;
        let hdr = (CfgBlock { id: 2, weight: 3, succ0: Option.None, succ1: Option.None })@;
        let body = (CfgBlock { id: 3, weight: 5, succ0: Option.None, succ1: Option.None })@;
        let latch = (CfgBlock { id: 4, weight: 7, succ0: Option.None, succ1: Option.None })@;
        let exit = (CfgBlock { id: 5, weight: 11, succ0: Option.None, succ1: Option.None })@;

        entry.succ0 = Option.Some(hdr);
        wire_loop(hdr, body, latch, exit);

        // Worklist with duplicate block entries and duplicate shared source spans.
        var worklist: Vec<(CfgBlock@lane, [u8]^)> = Vec.new();
        worklist.push((entry, header_span));
        worklist.push((hdr, header_span));
        worklist.push((body, body_span));
        worklist.push((latch, body_span));
        worklist.push((hdr, header_span));
        worklist.push((exit, body_span));
        (entry, worklist)
    };
    cfg.entry = Option.Some(published.0);

    // Rollback a failed speculative lane without disturbing the committed CFG.
    let rb = try_stage_bad(cfg~);
    var rb_code: i32 = 0;
    rb match {
        .ok(_) => { rb_code = 0; }
        .err(e) => { rb_code = e; }
    };

    // Traverse cyclic back-edge: entry -> hdr -> body -> latch -> hdr.
    var cycle_ok: i32 = 0;
    published.0.succ0 match {
        Option.Some(h) => {
            h.succ0 match {
                Option.Some(b) => {
                    b.succ0 match {
                        Option.Some(l) => {
                            l.succ0 match {
                                Option.Some(back) => {
                                    if back.id == h.id {
                                        cycle_ok = 1;
                                    }
                                }
                                Option.None() => {}
                            };
                        }
                        Option.None() => {}
                    };
                }
                Option.None() => {}
            };
        }
        Option.None() => {}
    };

    // Sum weights and first span byte across worklist rows (with duplicate hdr & header_span).
    var acc: i32 = 0;
    var i: i64 = 0;
    while i < published.1.len() {
        let row = published.1.at(i).*;
        acc = acc + row.0.weight + i32(row.1[0]);
        i = i + 1;
    }
    // weights: 2 + 3 + 5 + 7 + 3 + 11 = 31
    // span[0]: 1 + 1 + 5 + 5 + 1 + 5 = 18
    // acc = 49, rb_code = 7, cycle_ok = 1 -> 57
    if cycle_ok == 1 && rb_code == 7 && acc == 49 {
        return 57;
    }
    return 1;
}
"#;
    run_dual_native(&dir, "cyclic_cfg_e2e", src, 57);
    let _ = std::fs::remove_dir_all(&dir);
}

// =========================================================================
// Negative soundness tests (must be safely rejected before codegen)
// =========================================================================

#[test]
fn reject_elem_ref_live_across_vec_push() {
    let dir = temp_dir("neg-elem-ref-push");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    let x: i32 = 7;
    var u = Unit { entry: Option.None };
    var out: i32 = 0;
    let rows = lane: @u {
        let a = (Block { id: 1 })@;
        let b = (Block { id: 2 })@;
        var v: Vec<(Block@lane, i32^)> = Vec.new();
        v.push((a, x^));
        let elem = v.at(0);
        v.push((b, x^));
        out = elem.*.0.id;
        v
    };
    return out + rows.at(0).*.0.id;
}
"#;
    expect_safe_reject(&dir, "neg_elem_ref_push", src, Some("loan"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_mutate_shared_external_while_composite_rows_live() {
    let dir = temp_dir("neg-mutate-ext-rows");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    var x: i32 = 7;
    var u = Unit { entry: Option.None };
    let rows = lane: @u {
        let a = (Block { id: 1 })@;
        let b = (Block { id: 2 })@;
        var v: Vec<(Block@lane, i32^)> = Vec.new();
        v.push((a, x^));
        v.push((b, x^));
        v
    };
    x = 99;
    return rows.at(0).*.1.* + rows.at(1).*.1.*;
}
"#;
    expect_safe_reject(
        &dir,
        "neg_mutate_ext_rows",
        src,
        Some("conflicting access to `x`"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_escaping_lane_local_shared_ref_in_rows() {
    let dir = temp_dir("neg-local-lane-rows");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    var u = Unit { entry: Option.None };
    let rows = lane: @u {
        let local_x: i32 = 7;
        let a = (Block { id: 1 })@;
        var v: Vec<(Block@lane, i32^)> = Vec.new();
        v.push((a, local_x^));
        v
    };
    return rows.at(0).*.1.*;
}
"#;
    expect_safe_reject(&dir, "neg_local_lane_rows", src, None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_mutate_shared_external_after_copying_row_tuple() {
    let dir = temp_dir("neg-mutate-after-row-copy");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    var x: i32 = 7;
    var u = Unit { entry: Option.None };
    let rows = lane: @u {
        let a = (Block { id: 1 })@;
        var v: Vec<(Block@lane, i32^)> = Vec.new();
        v.push((a, x^));
        v
    };
    let r0 = rows.at(0).*;
    x = 88;
    return r0.0.id + r0.1.*;
}
"#;
    expect_safe_reject(&dir, "neg_mutate_after_row_copy", src, Some("loan"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_owner_move_declared_after_batch_drop_order() {
    let dir = temp_dir("neg-owner-move-drop-order");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    let buf: [u8; 3] = [10u8, 20u8, 30u8];
    let slice: [u8]^ = buf[0..3]^;
    var u = Unit { entry: Option.None };
    let batch = lane: @u {
        let a = (Block { id: 17 })@;
        var v: Vec<Block@lane> = Vec.new();
        v.push(a);
        (v, slice)
    };
    // Declaring u2 AFTER batch means u2 would drop before batch!
    let u2 = u;
    return batch.0.at(0).*.id + i32(batch.1[0]);
}
"#;
    expect_safe_reject(
        &dir,
        "neg_owner_move_drop_order",
        src,
        Some("EscapingLocalBorrow"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_duplicate_exclusive_ref_in_composite_vec_rows() {
    let dir = temp_dir("neg-dup-exclusive-rows");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit {
    entry: Block@?,
}

fn main() -> i32 {
    var x: i32 = 7;
    var u = Unit { entry: Option.None };
    let rows = lane: @u {
        let a = (Block { id: 1 })@;
        let b = (Block { id: 2 })@;
        var v: Vec<(Block@lane, i32~)> = Vec.new();
        v.push((a, x~));
        v.push((b, x~));
        v
    };
    return rows.at(0).*.1.* + rows.at(1).*.1.*;
}
"#;
    expect_safe_reject(&dir, "neg_dup_exclusive_rows", src, Some("loan"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reject_mix_two_compact_scopes_in_one_vec() {
    let dir = temp_dir("neg-mix-compact-scopes");
    let src = r#"
struct Block {
    id: i32,
}

struct @Unit: u32 {
    entry: Block@?,
}

fn main() -> i32 {
    var u1 = Unit { entry: Option.None };
    var u2 = Unit { entry: Option.None };
    let a = (Block { id: 1 })@u1;
    let b = (Block { id: 2 })@u2;
    var v: Vec<Block@u1> = Vec.new();
    v.push(a);
    v.push(b);
    return v.at(0).*.id + v.at(1).*.id;
}
"#;
    // Keep the dereference case. Mixed provenance can also make compact
    // dereference lowering fail before the push is checked.
    expect_safe_reject(&dir, "neg_mix_compact_scopes", src, None);
    let same = src.replace(")@u2;", ")@u1;");
    assert_ne!(same, src);
    run_dual_native(&dir, "same_compact_scope", &same, 3);

    // Isolate the second push from the compact dereference. A generic
    // lowering failure cannot satisfy this assertion.
    let pushes_only = src.replace("v.at(0).*.id + v.at(1).*.id", "i32(v.len())");
    assert_ne!(pushes_only, src);
    expect_safe_reject(
        &dir,
        "neg_mix_compact_push",
        &pushes_only,
        Some("cannot mix scope pointers from different scopes"),
    );
    let _ = std::fs::remove_dir_all(&dir);
}
