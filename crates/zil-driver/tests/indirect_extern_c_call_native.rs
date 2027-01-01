//! Indirect `extern "C" fn(...)` pointer call tests (`OpaqueKind::ForeignCallback`):
//! - Positive dual-backend (`clang-o0`/`clang-o2` and `llvmapi-o0`/`llvmapi-o2` when enabled)
//!   indirect calls of `c_callback(...)` values (mixed int/float/void/pointer params).
//! - Real C host vtable struct (`HostPassVTable`) compiled by `clang` and linked with ZIL,
//!   verifying C-ABI field layout (`_Static_assert`) and indirect vtable dispatch `(vt.encode)(...)`
//!   plus structured LLVM-API preflight on both host and `x86_64-pc-windows-msvc` targets.
//! - Compile-time safety negatives (`E-TRUST-REQUIRED`, non-C-ABI param/return rejection, arity).
//! - Independent `zil-check` rejection of forged Body IR calling `OpaqueTy::ForeignCallback`
//!   outside `UnsafeEnter`/`UnsafeExit` or with non-C-ABI parameter types.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, Span, TargetProfile};
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
    compile_source,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "zil-indirect-extern-c-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, src).expect("write source");
    path
}

fn dual_configs() -> Vec<(&'static str, NativeBackend, Optimization)> {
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

#[test]
fn indirect_extern_c_c_callback_roundtrip_executes_natively() {
    let dir = temp_dir("c-callback-roundtrip");
    let src = r#"
struct CallbackTable {
    pub add_scaled: extern "C" fn(i64, f64) -> i64,
    pub bump_in_place: extern "C" fn(i64, i32) -> i64,
    pub noop_void: extern "C" fn(i32) -> (),
}

fn impl_add_scaled(base: i64, factor: f64) -> i64 {
    if factor == 2.5f64 {
        return base * 2 + 5;
    }
    return base;
}

fn impl_bump(a: i64, b: i32) -> i64 {
    return a + i64(b);
}

fn impl_noop(tag: i32) {
    let _ = tag;
}

fn dispatch_through_table(tbl: CallbackTable^, x: i64) -> i64 {
    var out: i64 = 0;
    trust {
        // Call via both parenthesized field projection and local binding.
        let r1 = (tbl.add_scaled)(x, 2.5f64);
        let bump = tbl.bump_in_place;
        let r2 = bump(r1, 7);
        (tbl.noop_void)(1);
        out = r2;
    }
    return out;
}

fn call_passed_fn_ptr(f: extern "C" fn(i64, i32) -> i64, a: i64, b: i32) -> i64 {
    var res: i64 = 0;
    trust {
        res = f(a, b);
    }
    return res;
}

fn main() -> i32 {
    var tbl_res: i64 = 0;
    var param_res: i64 = 0;
    trust {
        let tbl = CallbackTable {
            add_scaled: c_callback(impl_add_scaled),
            bump_in_place: c_callback(impl_bump),
            noop_void: c_callback(impl_noop),
        };
        tbl_res = dispatch_through_table(tbl^, 10);
        param_res = call_passed_fn_ptr(c_callback(impl_bump), 30, 12);
    }
    // 10 * 2 + 5 + 7 = 32; 30 + 12 = 42
    if tbl_res != 32 { return 1; }
    if param_res != 42 { return 2; }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);

    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("cb-{label}{}", std::env::consts::EXE_SUFFIX));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "build failed ({label}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let out = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            out.status.code(),
            Some(0),
            "unexpected exit on {label}: stdout={:?} stderr={:?}",
            out.stdout,
            out.stderr
        );
    }
}

#[cfg(unix)]
#[test]
fn indirect_extern_c_vtable_c_host_links_and_executes_natively() {
    let dir = temp_dir("c-host-vtable");

    let c_src = r#"
#include <stdint.h>
#include <stddef.h>
#include <string.h>

typedef struct RectInstanceV1 {
    float bounds[4];
    float radii[4];
    float color[4];
    float stroke_width;
    uint32_t flags;
    uint32_t _pad0;
    uint32_t _pad1;
} RectInstanceV1;

_Static_assert(sizeof(RectInstanceV1) == 64, "RectInstanceV1 stride");
_Static_assert(offsetof(RectInstanceV1, bounds) == 0, "bounds");
_Static_assert(offsetof(RectInstanceV1, radii) == 16, "radii");
_Static_assert(offsetof(RectInstanceV1, color) == 32, "color");
_Static_assert(offsetof(RectInstanceV1, stroke_width) == 48, "stroke_width");
_Static_assert(offsetof(RectInstanceV1, flags) == 52, "flags");

typedef struct DrawBatchC {
    uint32_t kind_tag;
    uint32_t blend_tag;
    int32_t clip_x;
    int32_t clip_y;
    int32_t clip_w;
    int32_t clip_h;
    uint64_t texture_id;
    int64_t op_start;
    int64_t instance_count;
    float bounds[4];
    int32_t isolation_depth;
    uint8_t is_opaque;
    uint8_t _pad[3];
} DrawBatchC;

_Static_assert(sizeof(DrawBatchC) == 72, "DrawBatchC size");
_Static_assert(_Alignof(DrawBatchC) == 8, "DrawBatchC align");
_Static_assert(offsetof(DrawBatchC, texture_id) == 24, "texture_id");
_Static_assert(offsetof(DrawBatchC, bounds) == 48, "bounds");
_Static_assert(offsetof(DrawBatchC, is_opaque) == 68, "is_opaque");

typedef struct HostPassVTable {
    int32_t (*encode_rects)(void *ctx, const DrawBatchC *batch, const RectInstanceV1 *rects, uint32_t count);
    void (*record_ticket)(void *ctx, uint64_t ticket);
    int32_t (*finish_and_verify)(void *ctx);
} HostPassVTable;

typedef struct HostState {
    uint32_t magic;
    int32_t calls;
    uint32_t total_rects;
    float last_alpha;
    uint64_t last_ticket;
} HostState;

static HostState g_state;

static int32_t vt_encode_rects(void *ctx, const DrawBatchC *batch, const RectInstanceV1 *rects, uint32_t count) {
    HostState *s = (HostState *)ctx;
    if (!s || s->magic != 0xC0DEC0DEu || !batch || !rects) return -1;
    if (batch->kind_tag != 1u || batch->clip_w != 320 || batch->instance_count != (int64_t)count) return -2;
    if (rects[0].bounds[2] != 120.0f || rects[0].stroke_width != 1.5f || rects[0].flags != 0x5Au) return -3;
    s->calls += 1;
    s->total_rects += count;
    s->last_alpha = rects[0].color[3];
    return 0;
}

static void vt_record_ticket(void *ctx, uint64_t ticket) {
    HostState *s = (HostState *)ctx;
    if (s && s->magic == 0xC0DEC0DEu) {
        s->last_ticket = ticket;
    }
}

static int32_t vt_finish_and_verify(void *ctx) {
    HostState *s = (HostState *)ctx;
    if (!s || s->magic != 0xC0DEC0DEu) return -1;
    if (s->calls != 1 || s->total_rects != 2) return -2;
    if (s->last_alpha != 0.85f || s->last_ticket != 99ull) return -3;
    return 0;
}

static HostPassVTable g_vtable = {
    vt_encode_rects,
    vt_record_ticket,
    vt_finish_and_verify,
};

void *c_host_open_pass(void) {
    memset(&g_state, 0, sizeof(g_state));
    g_state.magic = 0xC0DEC0DEu;
    return (void *)&g_state;
}

const HostPassVTable *c_host_get_vtable(void) {
    return &g_vtable;
}
"#;
    let c_path = write_source(&dir, "host_vtable.c", c_src);
    let obj_path = dir.join("host_vtable.o");
    let clang_status = Command::new("clang")
        .args(["-c", "-O2", "-Wall", "-Wextra", "-Werror"])
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("invoke clang for C host vtable");
    assert!(
        clang_status.success(),
        "clang failed to compile C host vtable"
    );

    let zil_src = r#"
pub struct RectInstanceV1 {
    pub bounds: [f32; 4],
    pub radii: [f32; 4],
    pub color: [f32; 4],
    pub stroke_width: f32,
    pub flags: u32,
    pub _pad0: u32,
    pub _pad1: u32,
}

pub struct DrawBatchC {
    pub kind_tag: u32,
    pub blend_tag: u32,
    pub clip_x: i32,
    pub clip_y: i32,
    pub clip_w: i32,
    pub clip_h: i32,
    pub texture_id: u64,
    pub op_start: i64,
    pub instance_count: i64,
    pub bounds: [f32; 4],
    pub isolation_depth: i32,
    pub is_opaque: u8,
    pub _pad: [u8; 3],
}

pub struct HostPassVTable {
    pub encode_rects: extern "C" fn(c_void~&, DrawBatchC^&, RectInstanceV1^&, u32) -> i32,
    pub record_ticket: extern "C" fn(c_void~&, u64) -> (),
    pub finish_and_verify: extern "C" fn(c_void~&) -> i32,
}

extern "C" fn c_host_open_pass() -> c_void~&;
extern "C" fn c_host_get_vtable() -> HostPassVTable^&;

fn encode_via_vtable(
    ctx: c_void~&,
    vt: HostPassVTable^&,
    batch: DrawBatchC^,
    rects: [RectInstanceV1]^
) -> i32 {
    var rc: i32 = -100;
    trust {
        let table = vt.*;
        rc = (table.encode_rects)(ctx, batch.*.^&, rects[0].^&, u32(rects.len()));
        if rc != 0 { return rc; }
        let rec = table.record_ticket;
        rec(ctx, 99u64);
        rc = (table.finish_and_verify)(ctx);
    }
    return rc;
}

fn main() -> i32 {
    let rects: [RectInstanceV1; 2] = [
        RectInstanceV1 {
            bounds: [16.0f32, 24.0f32, 120.0f32, 32.0f32],
            radii: [6.0f32, 6.0f32, 6.0f32, 6.0f32],
            color: [0.15f32, 0.25f32, 0.45f32, 0.85f32],
            stroke_width: 1.5f32,
            flags: 0x5Au32,
            _pad0: 0u32,
            _pad1: 0u32,
        },
        RectInstanceV1 {
            bounds: [16.0f32, 64.0f32, 120.0f32, 32.0f32],
            radii: [4.0f32, 4.0f32, 4.0f32, 4.0f32],
            color: [0.10f32, 0.12f32, 0.14f32, 0.90f32],
            stroke_width: 1.0f32,
            flags: 0x01u32,
            _pad0: 0u32,
            _pad1: 0u32,
        },
    ];
    let batch = DrawBatchC {
        kind_tag: 1u32,
        blend_tag: 1u32,
        clip_x: 16,
        clip_y: 24,
        clip_w: 320,
        clip_h: 200,
        texture_id: 0u64,
        op_start: 0,
        instance_count: 2,
        bounds: [16.0f32, 24.0f32, 120.0f32, 72.0f32],
        isolation_depth: 0,
        is_opaque: 0u8,
        _pad: [0u8, 0u8, 0u8],
    };
    var rc: i32 = -1;
    trust {
        let ctx = c_host_open_pass();
        let vt = c_host_get_vtable();
        rc = encode_via_vtable(ctx, vt, batch^, rects[0..2]^);
    }
    return rc;
}
"#;
    let entry = write_source(&dir, "vtable_hud.zil", zil_src);

    // 1. Emit LLVM IR on host target, preflight for LLVM-API, link with C host vtable, and run (O0 & O2).
    for (opt_tag, opt_flag) in [("o0", "-O0"), ("o2", "-O2")] {
        let out_stub = dir.join(format!("vtable-{opt_tag}"));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: if opt_tag == "o2" {
                    Optimization::O2
                } else {
                    Optimization::O0
                },
                backend: NativeBackend::Clang,
                clang: Some(PathBuf::from("/bin/true")),
                output: Some(out_stub.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "ZIL IR emit failed ({opt_tag}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let ll_path = PathBuf::from(format!("{}.ll", out_stub.display()));
        let ir_text = std::fs::read_to_string(&ll_path).expect("read emitted .ll");
        let host_triple = TargetProfile::host_llvm().triple;
        zil_backend_llvm::preflight_structured_ir(&ir_text, &host_triple, "vtable-host-preflight")
            .expect("host vtable IR must pass structured LLVM-API preflight");

        let linked_exe = dir.join(format!("vtable-linked-{opt_tag}"));
        let link_status = Command::new("clang")
            .arg(opt_flag)
            .arg(&ll_path)
            .arg(&obj_path)
            .args(["-lpthread", "-lm", "-o"])
            .arg(&linked_exe)
            .status()
            .expect("link ZIL IR with C host vtable");
        assert!(link_status.success(), "clang link failed ({opt_tag})");

        let run = Command::new(&linked_exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run linked vtable executable");
        assert_eq!(
            run.status.code(),
            Some(0),
            "C host vtable execution failed ({opt_tag}): code={:?}",
            run.status.code()
        );
    }

    // 2. Also verify x86_64-pc-windows-msvc IR emission and structured preflight!
    let win_stub = dir.join("vtable-win64.exe");
    let mut win_session = CompilationSession::new();
    let win_report = win_session.compile_path(
        &entry,
        &CompileOptions {
            stop_after: Stage::Build,
            target: TargetProfile::windows_x64_llvm(),
            optimization: Optimization::O2,
            backend: NativeBackend::Clang,
            clang: Some(PathBuf::from("/bin/true")),
            output: Some(win_stub.clone()),
            codegen: CodegenOptions { units: 1, jobs: 1 },
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        win_report.status,
        ResultCategory::Success,
        "Win64 vtable IR emit failed: {:?}",
        win_report.diagnostics
    );
    let win_ir =
        std::fs::read_to_string(format!("{}.ll", win_stub.display())).expect("read win64 .ll");
    assert!(win_ir.contains("target triple = \"x86_64-pc-windows-msvc\""));
    zil_backend_llvm::preflight_structured_ir(
        &win_ir,
        &TargetProfile::windows_x64_llvm().triple,
        "vtable-win64-preflight",
    )
    .expect("Win64 vtable IR must pass structured LLVM-API preflight");
}

#[cfg(unix)]
#[test]
fn indirect_extern_c_narrow_integers_c_host_and_callbacks_native() {
    let dir = temp_dir("narrow-int-abi");

    // Independently compiled with `clang -O2 -c`, where SysV x86_64 C ABI assumes
    // caller sign-extension for int8_t/int16_t, caller zero-extension for uint8_t/uint16_t,
    // and callee sign/zero-extension on narrow integer return values.
    let c_src = r#"
#include <stdint.h>

static int32_t tbl_read_i8(int8_t x) { return (int32_t)x; }
static int32_t tbl_read_u8(uint8_t x) { return (int32_t)x; }
static int32_t tbl_read_i16(int16_t x) { return (int32_t)x; }
static int32_t tbl_read_u16(uint16_t x) { return (int32_t)x; }

static int8_t tbl_ret_i8(int32_t x) { return (int8_t)x; }
static uint8_t tbl_ret_u8(int32_t x) { return (uint8_t)x; }
static int16_t tbl_ret_i16(int32_t x) { return (int16_t)x; }
static uint16_t tbl_ret_u16(int32_t x) { return (uint16_t)x; }

typedef struct NarrowAbiTable {
    int32_t (*read_i8)(int8_t);
    int32_t (*read_u8)(uint8_t);
    int32_t (*read_i16)(int16_t);
    int32_t (*read_u16)(uint16_t);
    int8_t (*ret_i8)(int32_t);
    uint8_t (*ret_u8)(int32_t);
    int16_t (*ret_i16)(int32_t);
    uint16_t (*ret_u16)(int32_t);
} NarrowAbiTable;

static NarrowAbiTable g_narrow = {
    tbl_read_i8,
    tbl_read_u8,
    tbl_read_i16,
    tbl_read_u16,
    tbl_ret_i8,
    tbl_ret_u8,
    tbl_ret_i16,
    tbl_ret_u16,
};

const NarrowAbiTable *c_narrow_table(void) {
    return &g_narrow;
}

int32_t c_direct_read_i8(int8_t x) { return (int32_t)x; }
int32_t c_direct_read_u8(uint8_t x) { return (int32_t)x; }
int32_t c_direct_read_i16(int16_t x) { return (int32_t)x; }
int32_t c_direct_read_u16(uint16_t x) { return (int32_t)x; }
int8_t c_direct_ret_i8(int32_t x) { return (int8_t)x; }
uint8_t c_direct_ret_u8(int32_t x) { return (uint8_t)x; }
int16_t c_direct_ret_i16(int32_t x) { return (int16_t)x; }
uint16_t c_direct_ret_u16(int32_t x) { return (uint16_t)x; }

int32_t c_host_call_cb_i8(int8_t (*cb)(int8_t), int8_t (*again)(int8_t), int8_t v) {
    if (cb != again) return -99999;
    return (int32_t)cb(v);
}

int32_t c_host_call_cb_u8(uint8_t (*cb)(uint8_t), uint8_t v) {
    return (int32_t)cb(v);
}

int32_t c_host_call_cb_i16(int16_t (*cb)(int16_t), int16_t (*again)(int16_t), int16_t v) {
    if (cb != again) return -99999;
    return (int32_t)cb(v);
}

int32_t c_host_call_cb_u16(uint16_t (*cb)(uint16_t), uint16_t v) {
    return (int32_t)cb(v);
}
"#;
    let c_path = write_source(&dir, "narrow_abi.c", c_src);
    let obj_path = dir.join("narrow_abi_o2.o");
    let clang_status = Command::new("clang")
        .args(["-c", "-O2", "-Wall", "-Wextra", "-Werror"])
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .status()
        .expect("compile narrow_abi.c with clang -O2");
    assert!(clang_status.success(), "clang -O2 compile failed");

    let zil_src = r#"
pub struct NarrowAbiTable {
    pub read_i8: extern "C" fn(i8) -> i32,
    pub read_u8: extern "C" fn(u8) -> i32,
    pub read_i16: extern "C" fn(i16) -> i32,
    pub read_u16: extern "C" fn(u16) -> i32,
    pub ret_i8: extern "C" fn(i32) -> i8,
    pub ret_u8: extern "C" fn(i32) -> u8,
    pub ret_i16: extern "C" fn(i32) -> i16,
    pub ret_u16: extern "C" fn(i32) -> u16,
}

extern "C" fn c_narrow_table() -> NarrowAbiTable^&;
extern "C" fn c_direct_read_i8(x: i8) -> i32;
extern "C" fn c_direct_read_u8(x: u8) -> i32;
extern "C" fn c_direct_read_i16(x: i16) -> i32;
extern "C" fn c_direct_read_u16(x: u16) -> i32;
extern "C" fn c_direct_ret_i8(x: i32) -> i8;
extern "C" fn c_direct_ret_u8(x: i32) -> u8;
extern "C" fn c_direct_ret_i16(x: i32) -> i16;
extern "C" fn c_direct_ret_u16(x: i32) -> u16;
extern "C" fn c_host_call_cb_i8(cb: extern "C" fn(i8) -> i8, again: extern "C" fn(i8) -> i8, v: i8) -> i32;
extern "C" fn c_host_call_cb_u8(cb: extern "C" fn(u8) -> u8, v: u8) -> i32;
extern "C" fn c_host_call_cb_i16(cb: extern "C" fn(i16) -> i16, again: extern "C" fn(i16) -> i16, v: i16) -> i32;
extern "C" fn c_host_call_cb_u16(cb: extern "C" fn(u16) -> u16, v: u16) -> i32;

fn zil_echo_i8(x: i8) -> i8 { return x; }
fn zil_echo_u8(x: u8) -> u8 { return x; }
fn zil_echo_i16(x: i16) -> i16 { return x; }
fn zil_echo_u16(x: u16) -> u16 { return x; }

fn main() -> i32 {
    var rc: i32 = 0;
    trust {
        let tbl = c_narrow_table().*;

        // Indirect calls through C vtable: signed & unsigned narrow integer args
        if (tbl.read_i8)(-1i8) != -1 { return 1; }
        if (tbl.read_i8)(-128i8) != -128 { return 2; }
        if (tbl.read_i8)(127i8) != 127 { return 3; }
        if (tbl.read_u8)(0u8) != 0 { return 4; }
        if (tbl.read_u8)(128u8) != 128 { return 5; }
        if (tbl.read_u8)(255u8) != 255 { return 6; }
        if (tbl.read_i16)(-1i16) != -1 { return 7; }
        if (tbl.read_i16)(-32768i16) != -32768 { return 8; }
        if (tbl.read_i16)(32767i16) != 32767 { return 9; }
        if (tbl.read_u16)(0u16) != 0 { return 10; }
        if (tbl.read_u16)(32768u16) != 32768 { return 11; }
        if (tbl.read_u16)(65535u16) != 65535 { return 12; }

        // Indirect calls through C vtable: narrow integer returns
        if i32((tbl.ret_i8)(-1)) != -1 { return 13; }
        if i32((tbl.ret_i8)(-128)) != -128 { return 14; }
        if i32((tbl.ret_u8)(255)) != 255 { return 15; }
        if i32((tbl.ret_i16)(-1)) != -1 { return 16; }
        if i32((tbl.ret_i16)(-32768)) != -32768 { return 17; }
        if i32((tbl.ret_u16)(65535)) != 65535 { return 18; }

        // Direct extern "C" calls: narrow integer args & returns
        if c_direct_read_i8(-1i8) != -1 { return 19; }
        if c_direct_read_u8(255u8) != 255 { return 20; }
        if c_direct_read_i16(-1i16) != -1 { return 21; }
        if c_direct_read_u16(65535u16) != 65535 { return 22; }
        if i32(c_direct_ret_i8(-1)) != -1 { return 23; }
        if i32(c_direct_ret_u8(255)) != 255 { return 24; }
        if i32(c_direct_ret_i16(-32768)) != -32768 { return 25; }
        if i32(c_direct_ret_u16(65535)) != 65535 { return 26; }

        // ZIL c_callback passed to Clang -O2 C host (verifying callee return sign/zero-ext & ptr identity)
        let cb_i8 = c_callback(zil_echo_i8);
        let cb_u8 = c_callback(zil_echo_u8);
        let cb_i16 = c_callback(zil_echo_i16);
        let cb_u16 = c_callback(zil_echo_u16);
        if c_host_call_cb_i8(cb_i8, c_callback(zil_echo_i8), -1i8) != -1 { return 27; }
        if c_host_call_cb_i8(cb_i8, c_callback(zil_echo_i8), -128i8) != -128 { return 28; }
        if c_host_call_cb_u8(cb_u8, 255u8) != 255 { return 29; }
        if c_host_call_cb_i16(cb_i16, c_callback(zil_echo_i16), -1i16) != -1 { return 30; }
        if c_host_call_cb_i16(cb_i16, c_callback(zil_echo_i16), -32768i16) != -32768 { return 31; }
        if c_host_call_cb_u16(cb_u16, 65535u16) != 65535 { return 32; }

        // ZIL calling its own narrow c_callback indirectly via extern "C" fn
        if i32(cb_i8(-1i8)) != -1 { return 33; }
        if i32(cb_u8(255u8)) != 255 { return 34; }
        if i32(cb_i16(-1i16)) != -1 { return 35; }
        if i32(cb_u16(65535u16)) != 65535 { return 36; }

        rc = 0;
    }
    return rc;
}
"#;
    let entry = write_source(&dir, "narrow_main.zil", zil_src);

    // 1. Dual-backend (Clang O0/O2 + LLVM-API O0/O2 when enabled) via CompilationSession with extra_c_sources.
    for (label, backend, opt) in dual_configs() {
        let exe = dir.join(format!("narrow-{label}"));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend,
                extra_c_sources: vec![c_path.clone()],
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "narrow ABI build failed ({label}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let run = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap_or_else(|e| panic!("failed to run {}: {e}", exe.display()));
        assert_eq!(
            run.status.code(),
            Some(0),
            "narrow ABI execution failed ({label}): code={:?}",
            run.status.code()
        );
    }

    // 2. Multi-CGU (units=3) build linked with C host to verify cross-CGU c_callback wrapper decls.
    {
        let exe = dir.join("narrow-multi-cgu");
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &entry,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: Optimization::O2,
                backend: NativeBackend::Clang,
                extra_c_sources: vec![c_path.clone()],
                output: Some(exe.clone()),
                codegen: CodegenOptions { units: 3, jobs: 2 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "narrow ABI multi-CGU build failed: {:?}",
            report.diagnostics
        );
        let run = Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run multi-CGU narrow ABI binary");
        assert_eq!(run.status.code(), Some(0));
    }

    // 3. Independently compiled C object (`clang -O2 -c`) linked against ZIL IR at both O0 and O2,
    // matching the exact cross-TU C ABI boundary where C assumes caller/callee narrow-int extension.
    let verified = zil_driver::body_pipeline::verify_body_program(&[("narrow_main.zil", zil_src)])
        .expect("narrow ABI program must verify");

    let linux_ir = zil_backend_llvm::emit_verified_body_for_target(
        &verified,
        true,
        &TargetProfile::linux_x64_llvm().triple,
    )
    .expect("emit Linux x64 IR");
    let ll_path = write_source(&dir, "narrow_main.ll", &linux_ir);
    for (opt_tag, opt_flag) in [("o0", "-O0"), ("o2", "-O2")] {
        let linked_exe = dir.join(format!("narrow-cross-tu-{opt_tag}"));
        let status = Command::new("clang")
            .arg(opt_flag)
            .arg(&ll_path)
            .arg(&obj_path)
            .args(["-lpthread", "-lm", "-o"])
            .arg(&linked_exe)
            .status()
            .expect("link ZIL IR with precompiled C -O2 object");
        assert!(status.success(), "cross-TU link failed ({opt_tag})");
        let run = Command::new(&linked_exe)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run cross-TU narrow ABI executable");
        assert_eq!(
            run.status.code(),
            Some(0),
            "cross-TU narrow ABI execution failed ({opt_tag}): code={:?}",
            run.status.code()
        );
    }

    // 4. Target-specific IR attribute & structured preflight assertions (Linux SysV x64 vs Win64 MSVC).
    zil_backend_llvm::preflight_structured_ir(
        &linux_ir,
        &TargetProfile::linux_x64_llvm().triple,
        "narrow-linux-preflight",
    )
    .expect("Linux x64 narrow ABI IR must pass structured preflight");
    assert!(linux_ir.contains("declare i32 @c_direct_read_i8(i8 signext)"));
    assert!(linux_ir.contains("declare i32 @c_direct_read_u8(i8 zeroext)"));
    assert!(linux_ir.contains("declare i32 @c_direct_read_i16(i16 signext)"));
    assert!(linux_ir.contains("declare i32 @c_direct_read_u16(i16 zeroext)"));
    assert!(linux_ir.contains("declare signext i8 @c_direct_ret_i8(i32)"));
    assert!(linux_ir.contains("declare zeroext i8 @c_direct_ret_u8(i32)"));
    assert!(linux_ir.contains("declare signext i16 @c_direct_ret_i16(i32)"));
    assert!(linux_ir.contains("declare zeroext i16 @c_direct_ret_u16(i32)"));
    assert!(linux_ir.contains("(i8 signext -1)"));
    assert!(linux_ir.contains("(i8 zeroext 255)"));
    assert!(linux_ir.contains("(i16 signext -1)"));
    assert!(linux_ir.contains("(i16 zeroext 65535)"));
    assert!(linux_ir.contains("call signext i8 %"));
    assert!(linux_ir.contains("call zeroext i8 %"));
    assert!(linux_ir.contains("call signext i16 %"));
    assert!(linux_ir.contains("call zeroext i16 %"));
    assert!(linux_ir.contains("define internal signext i8 @__zil_c_cb_"));
    assert!(linux_ir.contains("define internal zeroext i8 @__zil_c_cb_"));
    assert!(linux_ir.contains("define internal signext i16 @__zil_c_cb_"));
    assert!(linux_ir.contains("define internal zeroext i16 @__zil_c_cb_"));

    let win_ir = zil_backend_llvm::emit_verified_body_for_target(
        &verified,
        true,
        &TargetProfile::windows_x64_llvm().triple,
    )
    .expect("emit Win64 IR");
    zil_backend_llvm::preflight_structured_ir(
        &win_ir,
        &TargetProfile::windows_x64_llvm().triple,
        "narrow-win64-preflight",
    )
    .expect("Win64 narrow ABI IR must pass structured preflight");
    assert!(
        !win_ir.contains("signext"),
        "Win64 MSVC C ABI must not emit signext on narrow integers:\n{win_ir}"
    );
    assert!(
        !win_ir.contains("zeroext"),
        "Win64 MSVC C ABI must not emit zeroext on narrow integers:\n{win_ir}"
    );
    assert!(
        !win_ir.contains("@__zil_c_cb_"),
        "Win64 MSVC narrow integer callbacks should not synthesize unnecessary extension wrappers"
    );
}

#[test]
fn indirect_extern_c_safety_negatives_reject_cleanly() {
    let cases: &[(&str, &str, &str)] = &[
        (
            "outside_trust",
            r#"
fn call_unsafe_ptr(f: extern "C" fn(i32) -> i32) -> i32 {
    return f(1);
}
fn main() -> i32 { return 0; }
"#,
            "E-UNSAFE-REQUIRED",
        ),
        (
            "non_c_abi_vec_param",
            r#"
fn call_bad_param(f: extern "C" fn(Vec<u8>) -> i32) -> i32 {
    var v: Vec<u8> = Vec.new();
    var r: i32 = 0;
    trust { r = f(v); }
    return r;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "non_c_abi_safe_ref_param",
            r#"
fn call_bad_ref(f: extern "C" fn(i32^) -> i32, x: i32^) -> i32 {
    var r: i32 = 0;
    trust { r = f(x); }
    return r;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "non_c_abi_return",
            r#"
fn call_bad_ret(f: extern "C" fn(i32) -> Vec<u8>) -> i32 {
    trust { let _ = f(1); }
    return 0;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "non_c_abi_bool_param",
            r#"
fn call_bad_bool(f: extern "C" fn(bool) -> i32) -> i32 {
    var r: i32 = 0;
    trust { r = f(true); }
    return r;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "non_c_abi_bool_return",
            r#"
fn call_bad_bool_ret(f: extern "C" fn(i32) -> bool) -> i32 {
    trust { let _ = f(1); }
    return 0;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "non_c_abi_struct_param",
            r#"
struct Pair { a: i32, b: i32, }
fn call_bad_struct(f: extern "C" fn(Pair) -> i32) -> i32 {
    var r: i32 = 0;
    trust { r = f(Pair { a: 1, b: 2 }); }
    return r;
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "dynamic_fn_ptr_to_c_callback",
            r#"
fn wrap_dynamic(f: fn(i8) -> i8) -> extern "C" fn(i8) -> i8 {
    return c_callback(f);
}
fn main() -> i32 { return 0; }
"#,
            "E-FFI-DECLARATION",
        ),
        (
            "arity_mismatch",
            r#"
fn call_bad_arity(f: extern "C" fn(i32, i32) -> i32) -> i32 {
    var r: i32 = 0;
    trust { r = f(1); }
    return r;
}
fn main() -> i32 { return 0; }
"#,
            "E-CALL-ARITY",
        ),
    ];

    for (name, src, expected_code) in cases {
        let unit = SourceUnit::new(FileId(0), ModuleId(0), format!("{name}.zil"), *src);
        let report = compile_source(
            &unit,
            &CompileOptions {
                stop_after: Stage::Verify,
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "negative case `{name}` must be SafeReject, got {:?}: {:?}",
            report.status,
            report.diagnostics
        );
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code.as_str() == *expected_code),
            "negative case `{name}` expected diagnostic `{expected_code}`, got {:?}",
            report.diagnostics
        );
    }
}

#[test]
fn zil_check_independently_rejects_forged_indirect_extern_c_calls() {
    use zil_check::{CheckBudget, check_module};
    use zil_ir::body::{
        Block, BlockId, Body, Callee, Certificate, FnId, FnRole, FnSig, Function,
        FunctionCertificate, Instruction, InstructionKind, IntTy, Local, LocalDecl, Module,
        ModuleTargetHeader, OpaqueTy, Operand, ParamEnv, Place, ResumeMode, Terminator, TyKind,
        TyTable,
    };

    let sp = Span::new(FileId(0), 0, 0);
    let cert = Certificate {
        functions: vec![FunctionCertificate {
            function: FnId(0),
            invariants: Vec::new(),
            arith_certs: Vec::new(),
        }],
    };

    // Case 1: Forged Body IR calling OpaqueTy::ForeignCallback OUTSIDE UnsafeEnter/UnsafeExit.
    {
        let mut tys = TyTable::new();
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let cb_ty = tys.intern(TyKind::Opaque(OpaqueTy::ForeignCallback {
            params: vec![i32_ty],
            result: i32_ty,
        }));
        let body = Body {
            param_count: 2,
            locals: vec![
                LocalDecl {
                    ty: cb_ty,
                    name: None,
                },
                LocalDecl {
                    ty: i32_ty,
                    name: None,
                },
                LocalDecl {
                    ty: i32_ty,
                    name: None,
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: i32_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::StorageLive(Local(2)),
                        span: sp,
                    }],
                    terminator: Terminator::Call {
                        callee: Callee::Indirect(Operand::Copy(Place::local(Local(0)))),
                        args: vec![Operand::Copy(Place::local(Local(1)))],
                        dest: Place::local(Local(2)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: sp,
                },
                Block {
                    instructions: vec![],
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(2))),
                    },
                    terminator_span: sp,
                },
            ],
        };
        let module = Module {
            target: ModuleTargetHeader::default(),
            tys,
            functions: vec![Function {
                name: "forged_untrusted_indirect_c".into(),
                sig: FnSig {
                    params: vec![cb_ty, i32_ty],
                    result: i32_ty,
                    type_params: 0,
                    region_params: 0,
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
        let err = check_module(module, &cert, CheckBudget { steps: 200_000 })
            .expect_err("zil-check must reject forged indirect extern C call outside trust block");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("trust"),
            "expected trust-block error from zil-check, got: {msg}"
        );
    }

    // Case 2: Forged Body IR calling OpaqueTy::ForeignCallback with non-C-ABI Vec<u8> param inside trust.
    {
        let mut tys = TyTable::new();
        let u8_ty = tys.intern(TyKind::Int(IntTy::U8));
        let i32_ty = tys.intern(TyKind::Int(IntTy::I32));
        let vec_ty = tys.intern(TyKind::Opaque(OpaqueTy::Vec { element: u8_ty }));
        let cb_ty = tys.intern(TyKind::Opaque(OpaqueTy::ForeignCallback {
            params: vec![vec_ty],
            result: i32_ty,
        }));
        let body = Body {
            param_count: 2,
            locals: vec![
                LocalDecl {
                    ty: cb_ty,
                    name: None,
                },
                LocalDecl {
                    ty: vec_ty,
                    name: None,
                },
                LocalDecl {
                    ty: i32_ty,
                    name: None,
                },
            ],
            captures: Vec::new(),
            closure: None,
            result: i32_ty,
            param_env: ParamEnv::default(),
            drop_flags: Vec::new(),
            blocks: vec![
                Block {
                    instructions: vec![
                        Instruction {
                            kind: InstructionKind::StorageLive(Local(2)),
                            span: sp,
                        },
                        Instruction {
                            kind: InstructionKind::UnsafeEnter,
                            span: sp,
                        },
                    ],
                    terminator: Terminator::Call {
                        callee: Callee::Indirect(Operand::Copy(Place::local(Local(0)))),
                        args: vec![Operand::Move(Place::local(Local(1)))],
                        dest: Place::local(Local(2)),
                        target: BlockId(1),
                        cancel: None,
                    },
                    terminator_span: sp,
                },
                Block {
                    instructions: vec![Instruction {
                        kind: InstructionKind::UnsafeExit,
                        span: sp,
                    }],
                    terminator: Terminator::Return {
                        value: Operand::Copy(Place::local(Local(2))),
                    },
                    terminator_span: sp,
                },
            ],
        };
        let module = Module {
            target: ModuleTargetHeader::default(),
            tys,
            functions: vec![Function {
                name: "forged_bad_abi_indirect_c".into(),
                sig: FnSig {
                    params: vec![cb_ty, vec_ty],
                    result: i32_ty,
                    type_params: 0,
                    region_params: 0,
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
        let err = check_module(module, &cert, CheckBudget { steps: 200_000 })
            .expect_err("zil-check must reject forged indirect extern C call with non-C-ABI param");
        let msg = format!("{err:?}");
        assert!(
            msg.contains("C value ABI"),
            "expected C value ABI error from zil-check, got: {msg}"
        );
    }
}
