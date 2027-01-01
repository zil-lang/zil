//! Dual-backend native, C-ABI, wire, and independent-verifier tests for
//! `#[align(N)]` struct lowering to LLVM storage alignment, inter-field
//! padding, tail padding, and over-aligned stack/scope/heap containers.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{Phase, ResultCategory, TargetProfile};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-struct-align-{name}-{}", std::process::id()));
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

fn emit_and_preflight_for_targets(label: &str, src: &str) -> (String, String) {
    let mut results = Vec::new();
    for (target, resolved) in [
        (
            TargetProfile::host_llvm(),
            zil_base::ResolvedTarget::host().expect("host target"),
        ),
        (
            TargetProfile::windows_x64_llvm(),
            zil_base::ResolvedTarget::WindowsX64,
        ),
    ] {
        let mut lowered =
            zil_typeck::lower_source(&format!("{label}.zil"), src).unwrap_or_else(|d| {
                panic!("lower_source failed for {label} ({}): {d:?}", target.triple)
            });
        lowered.module.target = zil_ir::body::ModuleTargetHeader::for_target(resolved);
        let cert = zil_solve::solve_module(&lowered.module, zil_solve::Budget { steps: 300_000 })
            .unwrap_or_else(|e| panic!("solve failed for {label} ({}): {e:?}", target.triple));
        let verified = zil_check::check_module(
            lowered.module,
            &cert,
            zil_check::CheckBudget { steps: 300_000 },
        )
        .unwrap_or_else(|e| panic!("check failed for {label} ({}): {e:?}", target.triple));
        let ir = zil_backend_llvm::emit_verified_body(&verified, true)
            .unwrap_or_else(|e| panic!("emit_verified_body failed for {label}: {e:?}"));
        zil_backend_llvm::preflight_structured_ir(&ir, &target.triple, "struct-align-fp")
            .unwrap_or_else(|e| {
                panic!(
                    "preflight_structured_ir failed for {label} ({}): {e:?}\n{ir}",
                    target.triple
                )
            });
        results.push(ir);
    }
    let win_ir = results.pop().expect("win ir");
    let host_ir = results.pop().expect("host ir");
    (host_ir, win_ir)
}

fn run_dual_native(
    dir: &Path,
    label: &str,
    src: &str,
    extra_c_sources: &[PathBuf],
    units: usize,
    expected_exit: i32,
) {
    let entry = dir.join(format!("{label}.zil"));
    std::fs::write(&entry, src).expect("write source");

    if !src.contains("import std.") {
        let _ = emit_and_preflight_for_targets(label, src);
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
            extra_c_sources: extra_c_sources.to_vec(),
            codegen: CodegenOptions { units, jobs: 1 },
            ..CompileOptions::default()
        };
        let report = session.compile_path(&entry, &opts);
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed for {label} ({cfg_label}): {:?}",
            report.diagnostics
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            out.status.code(),
            Some(expected_exit),
            "unexpected exit code for {label} ({cfg_label}): stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn expect_safe_reject(dir: &Path, label: &str, src: &str, expected_needle: &str) {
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
        "negative test {label} failed at Parse: {:?}",
        report.diagnostics
    );
    let joined = report
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        joined.contains(expected_needle),
        "expected `{expected_needle}` in diagnostics for {label}, got: {joined}"
    );
}

#[test]
fn struct_align_stack_arrays_and_composites_dual_native() {
    let dir = temp_dir("stack_composites");
    let src = r#"
#[align(16)]
struct Pack56 {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
    g: i32,
    flags: u32,
}

#[align(64)]
struct CacheLine {
    id: i32,
    tag: u8,
}

#[align(128)]
struct EmptyWide {}

struct OuterMixed {
    lead: u8,
    line: CacheLine,
    tail: u8,
}

#[align(64)]
struct GenAligned<T> {
    prefix: u8,
    val: T,
}

enum Choice {
    Small(u8),
    Aligned(CacheLine),
}

fn make_aligned_ok(id: i32) -> CacheLine!i32 {
    return .ok(CacheLine { id: id, tag: 7u8 });
}

fn make_aligned_err(code: i32) -> CacheLine!i32 {
    return .err(code);
}

fn check_generic<T>(v: T) -> usize {
    let arr: [GenAligned<T>; 2] = [
        GenAligned.<T> { prefix: 1u8, val: v },
        GenAligned.<T> { prefix: 2u8, val: v },
    ];
    let a0 = arr[0].^&.addr();
    let a1 = arr[1].^&.addr();
    if a0 % 64usize != 0usize { return 1usize; }
    if a1 % 64usize != 0usize { return 2usize; }
    if a1 - a0 != 64usize { return 3usize; }
    return 0usize;
}

fn main() -> i32 {
    // 1. 56-byte struct padded to 64 bytes with 16-byte alignment.
    let pad_byte0: u8 = 1u8;
    let packs: [Pack56; 2] = [
        Pack56 { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, flags: 8u32 },
        Pack56 { a: 11, b: 12, c: 13, d: 14, e: 15, f: 16, g: 17, flags: 18u32 },
    ];
    let p0 = packs[0].^&.addr();
    let p1 = packs[1].^&.addr();
    if p0 % 16usize != 0usize { return 1; }
    if p1 - p0 != 64usize { return 2; }
    if packs[0].flags != 8u32 || packs[1].flags != 18u32 || pad_byte0 != 1u8 { return 3; }

    // 2. 64-byte cache-line aligned struct and array stride.
    let pad_byte1: u8 = 2u8;
    let lines: [CacheLine; 3] = [
        CacheLine { id: 10, tag: 1u8 },
        CacheLine { id: 20, tag: 2u8 },
        CacheLine { id: 30, tag: 3u8 },
    ];
    let l0 = lines[0].^&.addr();
    let l1 = lines[1].^&.addr();
    let l2 = lines[2].^&.addr();
    if l0 % 64usize != 0usize || l1 % 64usize != 0usize || l2 % 64usize != 0usize { return 4; }
    if l1 - l0 != 64usize || l2 - l1 != 64usize { return 5; }
    if lines[2].id != 30 || lines[2].tag != 3u8 || pad_byte1 != 2u8 { return 6; }

    // 3. Empty #[align(128)] struct still gets 128-byte storage & stride.
    let empties: [EmptyWide; 2] = [EmptyWide {}, EmptyWide {}];
    let e0 = empties[0].^&.addr();
    let e1 = empties[1].^&.addr();
    if e0 % 128usize != 0usize || e1 % 128usize != 0usize { return 7; }
    if e1 - e0 != 128usize { return 8; }

    // 4. Outer struct embedding over-aligned field: inter-field padding + tail padding.
    let outers: [OuterMixed; 2] = [
        OuterMixed { lead: 5u8, line: CacheLine { id: 101, tag: 9u8 }, tail: 6u8 },
        OuterMixed { lead: 7u8, line: CacheLine { id: 202, tag: 8u8 }, tail: 4u8 },
    ];
    let o0 = outers[0].^&.addr();
    let o1 = outers[1].^&.addr();
    let oi0 = outers[0].line.^&.addr();
    let ot0 = outers[0].tail.^&.addr();
    if o0 % 64usize != 0usize || oi0 % 64usize != 0usize { return 9; }
    if oi0 - o0 != 64usize { return 10; }
    if ot0 - o0 != 128usize { return 11; }
    if o1 - o0 != 192usize { return 12; }
    if outers[1].lead != 7u8 || outers[1].line.id != 202 || outers[1].tail != 4u8 { return 13; }

    // 5. Tuple containing over-aligned element.
    let tup: (u8, CacheLine, u8) = (3u8, CacheLine { id: 77, tag: 4u8 }, 9u8);
    let t_base = tup.^&.addr();
    let t_mid = tup.1.^&.addr();
    if t_base % 64usize != 0usize || t_mid % 64usize != 0usize { return 14; }
    if t_mid - t_base != 64usize { return 15; }
    if tup.0 != 3u8 || tup.1.id != 77 || tup.2 != 9u8 { return 16; }

    // 6. Enum containing over-aligned variant payload.
    let choices: [Choice; 2] = [
        Choice.Aligned(CacheLine { id: 333, tag: 5u8 }),
        Choice.Small(42u8),
    ];
    let c0 = choices[0].^&.addr();
    let c1 = choices[1].^&.addr();
    if c0 % 64usize != 0usize || c1 % 64usize != 0usize { return 17; }
    if (c1 - c0) % 64usize != 0usize { return 18; }
    let matched_ok: i32 = choices[0] match {
        Choice.Aligned(v) => {
            if v.^&.addr() % 64usize != 0usize { return 19; }
            v.id + i32(v.tag)
        }
        Choice.Small(_) => 0,
    };
    if matched_ok != 338 { return 20; }

    // 7. ErrorUnion containing over-aligned ok arm.
    let r_ok = make_aligned_ok(55);
    if r_ok.^&.addr() % 64usize != 0usize { return 21; }
    let ok_val: i32 = r_ok match {
        .ok(v) => {
            if v.^&.addr() % 64usize != 0usize { return 22; }
            v.id + i32(v.tag)
        }
        .err(_) => -1,
    };
    if ok_val != 62 { return 23; }
    let r_err = make_aligned_err(99);
    let err_val: i32 = r_err match {
        .ok(_) => 0,
        .err(code) => code,
    };
    if err_val != 99 { return 24; }

    // 8. Closure capturing over-aligned struct alongside unaligned u8.
    let cap_tag: u8 = 11u8;
    let cap_line = CacheLine { id: 400, tag: 2u8 };
    let clos = (delta: i32) => {
        if cap_line.^&.addr() % 64usize != 0usize { return -1; }
        return cap_line.id + i32(cap_line.tag) + i32(cap_tag) + delta;
    };
    if clos(7) != 420 { return 25; }

    // 9. Generic #[align(64)] struct instantiation across distinct type args.
    if check_generic.<u32>(12u32) != 0usize { return 26; }
    if check_generic.<i64>(99i64) != 0usize { return 27; }

    return 0;
}
"#;
    run_dual_native(&dir, "stack_composites", src, &[], 3, 0);
}

#[test]
fn struct_align_heap_containers_and_scopes_dual_native() {
    let dir = temp_dir("heap_and_scopes");
    let src = r#"
struct DropStats {
    count: i64,
    id_sum: i64,
}

#[align(64)]
struct Tracked64 {
    id: i64,
    tag: u8,
    stats: DropStats~&,
}

impl Drop for Tracked64 {
    fn drop(self~) {
        trust {
            self.stats.*.count = self.stats.*.count + 1;
            self.stats.*.id_sum = self.stats.*.id_sum + self.id;
        }
    }
}

#[align(64)]
struct SendAligned64 {
    id: i64,
    tag: u8,
}

#[align(128)]
struct OverAlignedBlock {
    a: i64,
    b: i64,
}

trait Probe {
    fn check_align(self^) -> i32;
}

impl Probe for Tracked64 {
    fn check_align(self^) -> i32 {
        let p: Tracked64^& = self;
        if p.addr() % 64usize != 0usize { return 0; }
        return i32(self.id);
    }
}

struct @DynScope {
    pad: u8@?,
    a64: SendAligned64@?,
    a128: OverAlignedBlock@?,
}

struct @Compact32: u32 {
    pad: u8@?,
    a64: SendAligned64@?,
    a128: OverAlignedBlock@?,
}

fn main() -> i32 {
    var vec_stats = DropStats { count: 0, id_sum: 0 };
    var pool_stats = DropStats { count: 0, id_sum: 0 };
    var box_stats = DropStats { count: 0, id_sum: 0 };

    // 1. Vec<Tracked64>: push + grow + reserve + stride + alignment + Drop.
    {
        var v = Vec.<Tracked64>.new();
        var i: i64 = 0;
        while i < 20 {
            v.push(Tracked64 { id: i + 1, tag: u8(i), stats: vec_stats.~& });
            i = i + 1;
        }
        if !v.reserve(64) { return 1; }
        let base = v[0].^&.addr();
        if base % 64usize != 0usize { return 2; }
        var j: i64 = 0;
        while j < 20 {
            let elem_addr = v[j].^&.addr();
            if elem_addr % 64usize != 0usize { return 3; }
            if elem_addr - base != usize(j) * 64usize { return 4; }
            if v[j].id != j + 1 || v[j].tag != u8(j) { return 5; }
            j = j + 1;
        }
    }
    if vec_stats.count != 20 || vec_stats.id_sum != 210 { return 6; }

    // 2. Pool<Tracked64>: growth + freelist reuse + alignment + Drop.
    {
        var p = Pool.<Tracked64>.new();
        var keys = Vec.<Key<@p>>.new();
        var i: i64 = 0;
        while i < 12 {
            let k = p.put(Tracked64 { id: i + 100, tag: 1u8, stats: pool_stats.~& });
            keys.push(k);
            i = i + 1;
        }
        // Remove 4 slots so freelist reuse is exercised alongside aligned realloc.
        var r: i64 = 0;
        while r < 4 {
            let _ = p.remove(keys[r * 2]);
            r = r + 1;
        }
        var m: i64 = 0;
        while m < 6 {
            let k = p.put(Tracked64 { id: m + 200, tag: 2u8, stats: pool_stats.~& });
            keys.push(k);
            m = m + 1;
        }
        var check_i: i64 = 0;
        while check_i < keys.len() {
            p.get(keys[check_i]) match {
                Option.Some(item) => {
                    let ip: Tracked64^& = item;
                    if ip.addr() % 64usize != 0usize { return 7; }
                }
                Option.None() => {}
            };
            check_i = check_i + 1;
        }
    }
    // Total put = 18 items, all dropped either via remove or Pool drop.
    if pool_stats.count != 18 { return 8; }

    // 3. ScopeArena (`struct @DynScope`) and Compact Scope (`struct @Compact32: u32`).
    {
        var ds = DynScope { pad: Option.None, a64: Option.None, a128: Option.None };
        ds.pad = Option.Some(9u8@ds);
        ds.a64 = Option.Some(SendAligned64 { id: 31, tag: 3u8 }@ds);
        ds.a128 = Option.Some(OverAlignedBlock { a: 7, b: 8 }@ds);
        ds.a64 match {
            Option.Some(ptr64) => {
                if ptr64.*.^&.addr() % 64usize != 0usize { return 9; }
                if ptr64.id != 31 { return 10; }
            }
            Option.None() => { return 11; }
        };
        ds.a128 match {
            Option.Some(ptr128) => {
                if ptr128.*.^&.addr() % 128usize != 0usize { return 12; }
                if ptr128.a != 7 || ptr128.b != 8 { return 13; }
            }
            Option.None() => { return 14; }
        };

        var cs = Compact32 { pad: Option.None, a64: Option.None, a128: Option.None };
        cs.pad = Option.Some(5u8@cs);
        cs.a64 = Option.Some(SendAligned64 { id: 41, tag: 4u8 }@cs);
        cs.a128 = Option.Some(OverAlignedBlock { a: 17, b: 18 }@cs);
        cs.a64 match {
            Option.Some(cptr64) => {
                if cptr64.*.^&.addr() % 64usize != 0usize { return 15; }
                if cptr64.id != 41 { return 16; }
            }
            Option.None() => { return 17; }
        };
        cs.a128 match {
            Option.Some(cptr128) => {
                if cptr128.*.^&.addr() % 128usize != 0usize { return 18; }
                if cptr128.a != 17 || cptr128.b != 18 { return 19; }
            }
            Option.None() => { return 20; }
        };
    }

    // 4. Box<dyn Probe> over-aligned heap allocation + aligned free on Drop.
    {
        let boxed = box_new.<dyn Probe>(Tracked64 { id: 88, tag: 8u8, stats: box_stats.~& }) match {
            .ok(b) => b,
            .err(_) => { return 22; }
        };
        if boxed.check_align() != 88 { return 23; }
    }
    if box_stats.count != 1 || box_stats.id_sum != 88 { return 24; }

    return 0;
}
"#;
    run_dual_native(&dir, "heap_and_scopes", src, &[], 2, 0);

    // 5. Mutex<OverAlignedBlock> over-aligned payload offset + aligned heap free.
    let mutex_src = r#"
import std.task;

#[align(128)]
struct OverAlignedBlock {
    a: i64,
    b: i64,
}

fn main() -> i32 {
    let mu = task.Mutex.<OverAlignedBlock>.new(OverAlignedBlock { a: 1001, b: 2002 });
    {
        var g = mu.lock();
        let ro: OverAlignedBlock^& = g.get();
        if ro.addr() % 128usize != 0usize { return 1; }
        if g.get().a != 1001 || g.get().b != 2002 { return 2; }
        g.get_mut().a = 3003;
    }
    {
        let g2 = mu.lock();
        let ro2: OverAlignedBlock^& = g2.get();
        if ro2.addr() % 128usize != 0usize { return 3; }
        if g2.get().a != 3003 || g2.get().b != 2002 { return 4; }
    }
    return 0;
}
"#;
    run_dual_native(&dir, "mutex_over_aligned", mutex_src, &[], 1, 0);
}

#[test]
fn struct_align_c_abi_parity_links_and_executes_natively() {
    let dir = temp_dir("c_abi_parity");
    let c_path = dir.join("align_host.c");
    std::fs::write(
        &c_path,
        r#"
#include <stdalign.h>
#include <stddef.h>
#include <stdint.h>

typedef struct GlyphSlotC {
    alignas(16) float x;
    float y, w, h;
    float u0, v0, u1, v1;
    uint32_t color;
    uint32_t clip_idx;
    uint32_t layer;
    uint32_t atlas_id;
    uint32_t glyph_id;
    uint32_t flags;
} GlyphSlotC;

_Static_assert(sizeof(GlyphSlotC) == 64, "GlyphSlotC must tail-pad from 56B to 64B");
_Static_assert(alignof(GlyphSlotC) == 16, "GlyphSlotC alignof must be 16");
_Static_assert(offsetof(GlyphSlotC, flags) == 52, "flags must be at offset 52");

typedef struct CacheBlockC {
    alignas(64) int32_t id;
    uint8_t tag;
} CacheBlockC;

_Static_assert(sizeof(CacheBlockC) == 64, "CacheBlockC must tail-pad to 64B");
_Static_assert(alignof(CacheBlockC) == 64, "CacheBlockC alignof must be 64");

typedef struct OuterFrameC {
    uint8_t lead;
    CacheBlockC blk;
    uint8_t tail;
} OuterFrameC;

_Static_assert(sizeof(OuterFrameC) == 192, "OuterFrameC size must be 192B");
_Static_assert(alignof(OuterFrameC) == 64, "OuterFrameC alignof must be 64");
_Static_assert(offsetof(OuterFrameC, blk) == 64, "OuterFrameC.blk offset must be 64");
_Static_assert(offsetof(OuterFrameC, tail) == 128, "OuterFrameC.tail offset must be 128");

int32_t c_verify_glyph_slots(const GlyphSlotC *slots, int32_t count) {
    if (!slots || count != 3) return 1;
    if (((uintptr_t)slots % 16u) != 0u) return 2;
    for (int32_t i = 0; i < count; i++) {
        if (((uintptr_t)&slots[i] % 16u) != 0u) return 3;
        if (slots[i].flags != (uint32_t)(100 + i)) return 4;
        if (slots[i].glyph_id != (uint32_t)(50 + i)) return 5;
    }
    return 0;
}

int32_t c_verify_outer_frames(const OuterFrameC *frames, int32_t count) {
    if (!frames || count != 2) return 10;
    if (((uintptr_t)frames % 64u) != 0u) return 11;
    for (int32_t i = 0; i < count; i++) {
        if (((uintptr_t)&frames[i] % 64u) != 0u) return 12;
        if (((uintptr_t)&frames[i].blk % 64u) != 0u) return 13;
        if (frames[i].lead != (uint8_t)(10 + i)) return 14;
        if (frames[i].blk.id != (int32_t)(700 + i)) return 15;
        if (frames[i].blk.tag != (uint8_t)(20 + i)) return 16;
        if (frames[i].tail != (uint8_t)(30 + i)) return 17;
    }
    return 0;
}
"#,
    )
    .expect("write C file");

    let src = r#"
#[align(16)]
struct GlyphSlot {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    color: u32,
    clip_idx: u32,
    layer: u32,
    atlas_id: u32,
    glyph_id: u32,
    flags: u32,
}

#[align(64)]
struct CacheBlock {
    id: i32,
    tag: u8,
}

struct OuterFrame {
    lead: u8,
    blk: CacheBlock,
    tail: u8,
}

extern "C" fn c_verify_glyph_slots(slots: c_void^&, count: i32) -> i32;
extern "C" fn c_verify_outer_frames(frames: c_void^&, count: i32) -> i32;

fn make_slot(i: u32) -> GlyphSlot {
    return GlyphSlot {
        x: 1.0f32, y: 2.0f32, w: 3.0f32, h: 4.0f32,
        u0: 0.0f32, v0: 0.0f32, u1: 1.0f32, v1: 1.0f32,
        color: 255u32, clip_idx: 0u32, layer: 1u32, atlas_id: 2u32,
        glyph_id: 50u32 + i, flags: 100u32 + i,
    };
}

fn main() -> i32 {
    let lead_pad: u8 = 1u8;
    let slots: [GlyphSlot; 3] = [make_slot(0u32), make_slot(1u32), make_slot(2u32)];
    let frames: [OuterFrame; 2] = [
        OuterFrame { lead: 10u8, blk: CacheBlock { id: 700, tag: 20u8 }, tail: 30u8 },
        OuterFrame { lead: 11u8, blk: CacheBlock { id: 701, tag: 21u8 }, tail: 31u8 },
    ];
    var rc1: i32 = -1;
    var rc2: i32 = -1;
    trust {
        rc1 = c_verify_glyph_slots(slots[0].^&, 3);
        rc2 = c_verify_outer_frames(frames[0].^&, 2);
    }
    if lead_pad != 1u8 { return 99; }
    if rc1 != 0 { return rc1; }
    if rc2 != 0 { return rc2; }
    return 0;
}
"#;
    run_dual_native(&dir, "c_abi_parity", src, &[c_path], 1, 0);
}

#[test]
fn struct_align_ir_wire_and_validation_contracts() {
    let dir = temp_dir("ir_wire_validation");

    // 1. Inspect LLVM IR on both Linux x64 and Windows x64 MSVC targets + wire v11 roundtrip.
    let src = r#"
#[align(16)]
struct Pad16 {
    a: i64,
    b: i64,
    c: i32,
}

#[align(64)]
struct Pad64 {
    x: i32,
}

struct Embed64 {
    lead: u8,
    inner: Pad64,
    tail: u8,
}

fn main() -> i32 {
    let p16 = Pad16 { a: 1, b: 2, c: 3 };
    let em = Embed64 { lead: 1u8, inner: Pad64 { x: 4 }, tail: 5u8 };
    return p16.c + em.inner.x - 7;
}
"#;
    let (host_ir, win_ir) = emit_and_preflight_for_targets("ir_check", src);
    for (name, ir) in [("host", &host_ir), ("win64", &win_ir)] {
        assert!(
            ir.contains(", align 16"),
            "{name} IR missing `, align 16` on alloca:\n{ir}"
        );
        assert!(
            ir.contains(", align 64"),
            "{name} IR missing `, align 64` on alloca:\n{ir}"
        );
        assert!(
            ir.contains("[60 x i8]") && ir.contains("[63 x i8]"),
            "{name} IR missing expected inter-field/tail padding arrays:\n{ir}"
        );
        assert!(
            ir.contains("{ i64, i64, i32, [12 x i8] }"),
            "{name} IR missing 32-byte tail-padded Pad16 layout:\n{ir}"
        );
    }

    // Wire v11 roundtrip must preserve `AdtDef.min_align`.
    let lowered = zil_typeck::lower_source("wire_align.zil", src).expect("lower_source");
    let encoded = zil_ir::body::encode_module(&lowered.module);
    let decoded = zil_ir::body::decode_module(&encoded).expect("decode_module");
    let mut found_16 = false;
    let mut found_64 = false;
    let mut found_none = false;
    for i in 0..decoded.tys.adt_count() {
        let def = decoded
            .tys
            .get_adt(zil_ir::body::AdtId(i as u32))
            .expect("adt");
        match def.name.as_str() {
            "Pad16" => {
                assert_eq!(def.min_align, Some(16));
                found_16 = true;
            }
            "Pad64" => {
                assert_eq!(def.min_align, Some(64));
                found_64 = true;
            }
            "Embed64" => {
                assert_eq!(def.min_align, None);
                found_none = true;
            }
            _ => {}
        }
    }
    assert!(
        found_16 && found_64 && found_none,
        "wire roundtrip did not preserve expected AdtDef.min_align values"
    );

    // 2. Frontend compile-time rejections for invalid `#[align(N)]`.
    expect_safe_reject(
        &dir,
        "neg_align_zero",
        "#[align(0)]\nstruct Bad { x: i32 }\nfn main() -> i32 { return 0; }\n",
        "E-ATTR-ALIGN",
    );
    expect_safe_reject(
        &dir,
        "neg_align_non_pow2",
        "#[align(24)]\nstruct Bad { x: i32 }\nfn main() -> i32 { return 0; }\n",
        "E-ATTR-ALIGN",
    );
    expect_safe_reject(
        &dir,
        "neg_align_over_llvm_max",
        "#[align(1073741824)]\nstruct Bad { x: i32 }\nfn main() -> i32 { return 0; }\n",
        "E-ATTR-ALIGN",
    );

    // 3. Independent `zil-check` must reject forged `AdtDef.min_align` bypassing frontend.
    for bad_align in [0u32, 3u32, 1u32 << 30] {
        let mut forged = zil_typeck::lower_source("forged_align.zil", src)
            .expect("lower_source")
            .module;
        let cert =
            zil_solve::solve_module(&forged, zil_solve::Budget { steps: 300_000 }).expect("solve");
        // Tamper Pad16's min_align directly in IR.
        let mut tampered = false;
        for i in 0..forged.tys.adt_count() {
            let id = zil_ir::body::AdtId(i as u32);
            if let Some(def) = forged.tys.get_adt(id).cloned()
                && def.name == "Pad16"
            {
                let mut bad_def = def;
                bad_def.min_align = Some(bad_align);
                forged.tys.set_adt(id, bad_def);
                tampered = true;
                break;
            }
        }
        assert!(tampered, "failed to locate Pad16 ADT for forging test");
        let err = zil_check::check_module(forged, &cert, zil_check::CheckBudget { steps: 300_000 })
            .expect_err("zil-check must reject forged invalid AdtDef.min_align");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("min_align"),
            "expected min_align structural error for bad_align={bad_align}, got: {msg}"
        );
    }
}

#[test]
fn struct_align_async_ram_budget_and_capacity_report() {
    let dir = temp_dir("async_ram_budget");
    let aligned_src = r#"
import std.task;

#[align(64)]
struct Payload {
    id: i32,
}

fn run_job(x: i32) -> i32 {
    let lines: [Payload; 1024] = [Payload { id: x }; 1024];
    yield_now();
    let a0 = lines[0].^&.addr();
    let a_last = lines[1023].^&.addr();
    if a0 % 64usize != 0usize { return 1; }
    if a_last % 64usize != 0usize { return 2; }
    if a_last - a0 != 65472usize { return 3; }
    return lines[1023].id - x;
}

fn main() -> i32 {
    let h = go { run_job(123) };
    return h.wait();
}
"#;
    let aligned_entry = dir.join("aligned_ram_budget.zil");
    std::fs::write(&aligned_entry, aligned_src).expect("write aligned_ram_budget.zil");

    // 1. `--ram-budget 65536` MUST reject: `[Payload; 1024]` alone is 65,536 bytes.
    let mut session = CompilationSession::new();
    let tight_reject = session.compile_path(
        &aligned_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: zil_driver::AsyncDeploymentPolicy {
                ram_budget_bytes: Some(65_536),
                emit_capacity_report: true,
                ..zil_driver::AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        tight_reject.status,
        ResultCategory::SafeReject,
        "aligned [Payload; 1024] must reject --ram-budget 65536, got {:?}: {:?}",
        tight_reject.status,
        tight_reject.diagnostics
    );
    let diag_text = tight_reject
        .diagnostics
        .iter()
        .map(|d| format!("{}: {}", d.code, d.message))
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(
        diag_text.contains("E-ASYNC-RAM-BUDGET"),
        "expected E-ASYNC-RAM-BUDGET, got: {diag_text}"
    );

    // 2. Inspect unconstrained capacity report: `run_job` must report `frame_align == 64`
    //    and `frame_bytes >= 65536`, and `total_ram_upper_bound > 65536`.
    let report_only = session.compile_path(
        &aligned_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: zil_driver::AsyncDeploymentPolicy {
                emit_capacity_report: true,
                ..zil_driver::AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        report_only.status,
        ResultCategory::Success,
        "unconstrained verify failed: {:?}",
        report_only.diagnostics
    );
    let cap = report_only
        .async_capacity_report
        .as_ref()
        .expect("async capacity report");
    let run_job_entry = cap
        .entries
        .iter()
        .find(|e| e.name.ends_with("run_job"))
        .expect("run_job entry in capacity report");
    assert_eq!(
        run_job_entry.frame_align, 64,
        "run_job frame_align must reflect #[align(64)], got {:?}",
        run_job_entry
    );
    assert!(
        run_job_entry.frame_bytes >= 65_536,
        "run_job frame_bytes must cover 65,536-byte aligned array, got {:?}",
        run_job_entry
    );
    assert!(
        cap.total_ram_upper_bound > 65_536,
        "total_ram_upper_bound ({}) must exceed 65,536 bytes",
        cap.total_ram_upper_bound
    );

    // 3. Exact boundary: `exact_ram - 1` rejects; `exact_ram` builds & executes natively.
    let exact_ram = cap.total_ram_upper_bound;
    let below_exact = session.compile_path(
        &aligned_entry,
        &CompileOptions {
            stop_after: Stage::Verify,
            async_policy: zil_driver::AsyncDeploymentPolicy {
                ram_budget_bytes: Some(exact_ram - 1),
                emit_capacity_report: true,
                ..zil_driver::AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        below_exact.status,
        ResultCategory::SafeReject,
        "budget exact_ram - 1 ({}) must reject",
        exact_ram - 1
    );

    for (cfg_label, backend, opt) in backend_configs()
        .into_iter()
        .filter(|(_, _, opt)| *opt == Optimization::O0)
    {
        let exe = dir.join(format!(
            "aligned_ram_ok_{cfg_label}{}",
            std::env::consts::EXE_SUFFIX
        ));
        let mut s = CompilationSession::new();
        let rep = s.compile_path(
            &aligned_entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                async_policy: zil_driver::AsyncDeploymentPolicy {
                    ram_budget_bytes: Some(exact_ram),
                    emit_capacity_report: true,
                    ..zil_driver::AsyncDeploymentPolicy::default()
                },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep.status,
            ResultCategory::Success,
            "aligned exact_ram build failed ({cfg_label}): {:?}",
            rep.diagnostics
        );
        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run aligned_ram_ok");
        assert_eq!(
            out.status.code(),
            Some(0),
            "aligned_ram_ok ({cfg_label}) failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 4. Normal-aligned control: `[PlainPayload; 1024]` is 4,096 B and still fits `--ram-budget 65536`.
    let plain_src = r#"
import std.task;

struct PlainPayload {
    id: i32,
}

fn run_job(x: i32) -> i32 {
    let lines: [PlainPayload; 1024] = [PlainPayload { id: x }; 1024];
    yield_now();
    return lines[1023].id - x;
}

fn main() -> i32 {
    let h = go { run_job(123) };
    return h.wait();
}
"#;
    let plain_entry = dir.join("plain_ram_budget.zil");
    std::fs::write(&plain_entry, plain_src).expect("write plain_ram_budget.zil");
    let plain_exe = dir.join(format!("plain_ram_ok{}", std::env::consts::EXE_SUFFIX));
    let plain_rep = session.compile_path(
        &plain_entry,
        &CompileOptions {
            stop_after: Stage::Build,
            optimization: Optimization::O0,
            backend: NativeBackend::Clang,
            output: Some(plain_exe.clone()),
            async_policy: zil_driver::AsyncDeploymentPolicy {
                ram_budget_bytes: Some(65_536),
                emit_capacity_report: true,
                ..zil_driver::AsyncDeploymentPolicy::default()
            },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        plain_rep.status,
        ResultCategory::Success,
        "plain control must fit --ram-budget 65536: {:?}",
        plain_rep.diagnostics
    );
    let plain_cap = plain_rep
        .async_capacity_report
        .as_ref()
        .expect("plain capacity report");
    assert!(
        plain_cap.total_ram_upper_bound <= 65_536,
        "plain control total_ram_upper_bound ({}) should fit 65,536",
        plain_cap.total_ram_upper_bound
    );
    let plain_out = Command::new(&plain_exe)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run plain_ram_ok");
    assert_eq!(plain_out.status.code(), Some(0));
}

#[test]
fn struct_align_no_heap_async_zero_calloc_dual_native() {
    let dir = temp_dir("no_heap_zero_calloc");

    // Case A: direct single-task `--no-heap --default-task-capacity 1` with `#[align(64)]`.
    let single_src = r#"
import std.task;

#[align(64)]
struct Payload {
    id: i32,
}

fn run_job(x: i32) -> i32 {
    let line = Payload { id: x };
    yield_now();
    if line.^&.addr() % 64usize != 0usize { return 1; }
    return line.id - x;
}

fn main() -> i32 {
    let h = go { run_job(123) };
    return h.wait();
}
"#;

    // Case B: nested inline suspending callee + `try_join` + `select` with `#[align(64)]`
    // locals and returns, all running inside `--no-heap` with zero heap allocations.
    let nested_src = r#"
import std.task;

#[align(64)]
struct Payload {
    id: i32,
    tag: u8,
}

fn leaf_work(v: i32) -> Payload {
    let pad: u8 = 7u8;
    let local = Payload { id: v, tag: pad };
    yield_now();
    if local.^&.addr() % 64usize != 0usize {
        return Payload { id: -1, tag: 0u8 };
    }
    return local;
}

fn leaf_slow(v: i32) -> Payload {
    yield_now();
    return leaf_work(v);
}

fn fallible_arm(v: i32) -> Payload!i32 {
    let p = leaf_work(v);
    if p.^&.addr() % 64usize != 0usize { return .err(11); }
    if p.id < 0 { return .err(12); }
    return .ok(p);
}

fn run_nested(base: i32) -> i32 {
    let outer = Payload { id: base, tag: 1u8 };
    yield_now();
    if outer.^&.addr() % 64usize != 0usize { return 1; }

    let joined = task.try_join(
        () => fallible_arm(base + 1),
        () => fallible_arm(base + 2),
    );
    let pair_sum: i32 = joined match {
        .ok(pair) => {
            if pair.0.^&.addr() % 64usize != 0usize { return 2; }
            if pair.1.^&.addr() % 64usize != 0usize { return 3; }
            pair.0.id + pair.1.id
        }
        .err(code) => { return code; }
    };

    let sel_id: i32 = select {
        p = leaf_work(base + 10) => {
            if p.^&.addr() % 64usize != 0usize { return 4; }
            p.id
        }
        p = leaf_slow(base + 20) => {
            if p.^&.addr() % 64usize != 0usize { return 5; }
            p.id
        }
    };

    if outer.^&.addr() % 64usize != 0usize { return 6; }
    if pair_sum != (base + 1) + (base + 2) { return 7; }
    if sel_id != base + 10 && sel_id != base + 20 { return 8; }
    return 0;
}

fn main() -> i32 {
    let h = go { run_nested(40) };
    return h.wait();
}
"#;

    #[cfg(target_os = "linux")]
    let wrap_c = {
        let path = dir.join("noheap_align_wrap.c");
        std::fs::write(
            &path,
            r#"
#include <stddef.h>
#include <stdlib.h>
#include <unistd.h>
void *__wrap_calloc(size_t n, size_t sz) {
    (void)n; (void)sz;
    const char msg[] = "FORBIDDEN_CALLOC_IN_ALIGN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(97);
}
void *__wrap_malloc(size_t sz) {
    (void)sz;
    const char msg[] = "FORBIDDEN_MALLOC_IN_ALIGN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(98);
}
void *__wrap_realloc(void *p, size_t sz) {
    (void)p; (void)sz;
    const char msg[] = "FORBIDDEN_REALLOC_IN_ALIGN_NO_HEAP\n";
    (void)write(2, msg, sizeof(msg) - 1);
    _exit(99);
}
"#,
        )
        .expect("write noheap_align_wrap.c");
        path
    };

    for (label, src, task_cap) in [
        ("single_align64", single_src, 1u32),
        ("nested_try_join_select_align64", nested_src, 2u32),
    ] {
        let entry = dir.join(format!("{label}.zil"));
        std::fs::write(&entry, src).expect("write source");
        let policy = zil_driver::AsyncDeploymentPolicy {
            no_heap: true,
            default_group_capacity: Some(task_cap),
            emit_capacity_report: true,
            ..zil_driver::AsyncDeploymentPolicy::default()
        };

        let mut last_ll: Option<PathBuf> = None;
        let mut exact_ram: Option<u64> = None;

        for (cfg_label, backend, opt) in backend_configs() {
            let exe = dir.join(format!(
                "{label}_{cfg_label}{}",
                std::env::consts::EXE_SUFFIX
            ));
            let emit_dir = dir.join(format!("{label}_{cfg_label}_emit"));
            let mut session = CompilationSession::new();
            let report = session.compile_path(
                &entry,
                &CompileOptions {
                    stop_after: Stage::Build,
                    optimization: opt,
                    backend,
                    output: Some(exe.clone()),
                    emit_dir: Some(emit_dir),
                    async_policy: policy.clone(),
                    ..CompileOptions::default()
                },
            );
            assert_eq!(
                report.status,
                ResultCategory::Success,
                "--no-heap build failed for {label} ({cfg_label}): {:?}",
                report.diagnostics
            );
            let cap = report
                .async_capacity_report
                .as_ref()
                .expect("capacity report");
            assert!(cap.no_heap_storage.is_some(), "no_heap_storage present");
            exact_ram = Some(cap.total_ram_upper_bound);

            if let Some(ll_path) = report.artifacts.get("llvm") {
                let ir_text = std::fs::read_to_string(ll_path).expect("read emitted IR");
                for forbidden in [
                    "@__zil_aligned_alloc",
                    "@__zil_aligned_free",
                    "call ptr @calloc(",
                    "call ptr @malloc(",
                    "call ptr @realloc(",
                    "call void @free(",
                ] {
                    assert!(
                        !ir_text.contains(forbidden),
                        "--no-heap IR for {label} ({cfg_label}) must not contain `{forbidden}`"
                    );
                }
                last_ll = Some(ll_path.clone());
            }

            let out = Command::new(&exe)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .expect("run noheap binary");
            assert_eq!(
                out.status.code(),
                Some(0),
                "--no-heap binary {label} ({cfg_label}) failed: stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // Tight RAM budget boundary check under `--no-heap`.
        let exact_ram = exact_ram.expect("captured exact_ram");
        let mut session = CompilationSession::new();
        let rep_below = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Verify,
                async_policy: zil_driver::AsyncDeploymentPolicy {
                    ram_budget_bytes: Some(exact_ram - 1),
                    ..policy.clone()
                },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            rep_below.status,
            ResultCategory::SafeReject,
            "--no-heap {label} must reject ram_budget exact_ram - 1 ({})",
            exact_ram - 1
        );

        // On Linux, re-link the emitted LLVM IR at both -O0 and -O2 with
        // `-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc` to prove ZERO heap calls at runtime.
        #[cfg(target_os = "linux")]
        {
            let ll_path = last_ll.expect("captured llvm IR path");
            let clang = zil_backend_llvm::default_clang_path();
            for opt_flag in ["-O0", "-O2"] {
                let wrapped_bin = dir.join(format!("{label}_wrapped_{}.bin", &opt_flag[1..]));
                let link_status = Command::new(clang)
                    .arg(opt_flag)
                    .arg("-x")
                    .arg("ir")
                    .arg(&ll_path)
                    .arg("-x")
                    .arg("c")
                    .arg(&wrap_c)
                    .arg("-pthread")
                    .arg("-Wl,--wrap=calloc,--wrap=malloc,--wrap=realloc")
                    .arg("-o")
                    .arg(&wrapped_bin)
                    .status()
                    .expect("link wrapped --no-heap binary");
                assert!(
                    link_status.success(),
                    "wrapped link failed for {label} ({opt_flag})"
                );
                let wrapped_out = Command::new(&wrapped_bin)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .output()
                    .expect("run wrapped --no-heap binary");
                assert_eq!(
                    wrapped_out.status.code(),
                    Some(0),
                    "wrapped --no-heap binary {label} ({opt_flag}) triggered heap call or failed! stderr={}",
                    String::from_utf8_lossy(&wrapped_out.stderr)
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = last_ll;
    }
}
