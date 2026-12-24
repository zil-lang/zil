//! Dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when
//! `llvm-api` is enabled) native integration tests for ZUI architecture
//! foundation modules:
//! - `std.ui_font` (5x7 printable ASCII bitmap atlas, fallback box glyph,
//!   UTF-8 scalar stepping, zero-allocation text metrics)
//! - `std.ui_raster` (real 5x7 glyph rendering via `DrawText` and
//!   `draw_text_scaled`, partial dirty-rect rasterization via `rasterize_dirty`)
//! - `std.ui_scene` (`DirtyTracker`, `ZOrderCache`, `Theme.dark()` /
//!   `Theme.light()`, `Utf8TextBuffer`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use zil_base::ResultCategory;
use zil_driver::{
    CodegenOptions, CompilationSession, CompileOptions, NativeBackend, Optimization, Stage,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("zil-zui-arch-{name}-{}-{seq}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_source(dir: &Path, filename: &str, src: &str) -> PathBuf {
    let path = dir.join(filename);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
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

fn build_and_run_dual(dir: &Path, entry: &Path) -> i32 {
    let mut expected_code = None;
    for (label, backend, opt) in dual_configs() {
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
        assert_eq!(
            report.verification_runs, 1,
            "expected independent verify run ({label})"
        );

        let out = Command::new(&exe)
            .stdin(Stdio::null())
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
        if let Some(prev) = expected_code {
            assert_eq!(code, prev, "exit code mismatch on {label}");
        } else {
            expected_code = Some(code);
        }
    }
    expected_code.expect("at least one backend ran")
}

#[test]
fn zui_font_atlas_fidelity_utf8_metrics_and_scaled_rendering_dual_backend() {
    let dir = temp_dir("font-atlas");
    let src = r#"
import std.ui_font as font;
import std.ui_layout as layout;
import std.ui_raster as raster;

fn glyph_signature(code: u8) -> u64 {
    var acc: u64 = 0u64;
    var r: i64 = 0;
    while r < 7 {
        acc = (acc << 5u64) | u64(font.glyph_row_bits(code, r));
        r += 1;
    }
    return acc;
}

fn main() -> i32!raster.Error {
    // 1. Metric primitives & clamping
    if font.glyph_width() != 5 || font.glyph_height() != 7 {
        return 1;
    }
    if font.glyph_advance(0) != 6 || font.glyph_advance(1) != 6 || font.glyph_advance(2) != 12 {
        return 2;
    }
    if font.line_height(0) != 9 || font.line_height(1) != 9 || font.line_height(3) != 27 {
        return 3;
    }

    // 2. Authentic 5x7 glyph masks: 'A', 'B', '0', ' '
    // 'A' (65): apex at (2, 0), empty corners (0,0)/(4,0), full crossbar at row 4
    if !font.glyph_pixel(65u8, 2, 0) || font.glyph_pixel(65u8, 0, 0) || font.glyph_pixel(65u8, 4, 0) {
        return 4;
    }
    if font.glyph_row_bits(65u8, 4) != 31u8 {
        return 5;
    }
    if !font.glyph_pixel(65u8, 0, 6) || !font.glyph_pixel(65u8, 4, 6) || font.glyph_pixel(65u8, 2, 6) {
        return 6;
    }

    // 'B' (66): full left stem on col 0 across rows 0..7, distinct from 'A'
    var r: i64 = 0;
    while r < 7 {
        if !font.glyph_pixel(66u8, 0, r) {
            return 7;
        }
        r += 1;
    }
    if font.glyph_row_bits(66u8, 0) != 30u8 || font.glyph_row_bits(66u8, 3) != 30u8 {
        return 8;
    }

    // '0' (48): rounded top/bottom (01110 = 14) and center slash dot (2,3)
    if font.glyph_row_bits(48u8, 0) != 14u8 || font.glyph_row_bits(48u8, 6) != 14u8 {
        return 9;
    }
    if !font.glyph_pixel(48u8, 2, 3) {
        return 10;
    }

    // ' ' (32): all 35 pixels zero
    r = 0;
    while r < 7 {
        if font.glyph_row_bits(32u8, r) != 0u8 {
            return 11;
        }
        r += 1;
    }

    // Distinct signatures for 'A', 'B', '0', ' ', and fallback box
    let sig_a = glyph_signature(65u8);
    let sig_b = glyph_signature(66u8);
    let sig_0 = glyph_signature(48u8);
    let sig_sp = glyph_signature(32u8);
    let sig_fb = glyph_signature(255u8);
    if sig_sp != 0u64 || sig_a == sig_b || sig_a == sig_0 || sig_b == sig_0 || sig_a == sig_fb {
        return 12;
    }

    // All 94 non-space printable ASCII characters 33..=126 must be non-empty and distinct from fallback
    var code: i64 = 33;
    while code <= 126 {
        let s = glyph_signature(u8(code));
        if s == 0u64 || s == sig_fb {
            return 13;
        }
        code += 1;
    }

    // Control and non-ASCII bytes map to the same fallback box glyph
    if glyph_signature(0u8) != sig_fb || glyph_signature(10u8) != sig_fb || glyph_signature(127u8) != sig_fb {
        return 14;
    }
    if font.glyph_row_bits(255u8, 0) != 31u8 || font.glyph_row_bits(255u8, 6) != 31u8 || !font.glyph_pixel(255u8, 2, 3) {
        return 15;
    }

    // Out-of-bounds col/row safely return 0 / false
    if font.glyph_row_bits(65u8, -1) != 0u8 || font.glyph_row_bits(65u8, 7) != 0u8 {
        return 16;
    }
    if font.glyph_pixel(65u8, -1, 0) || font.glyph_pixel(65u8, 5, 0) || font.glyph_pixel(65u8, 0, 7) {
        return 17;
    }

    // 3. UTF-8 codepoint counting, boundary stepping, and width measurement
    let mixed = "Hi世界!";
    if mixed.len() != 9 {
        return 18;
    }
    if font.count_codepoints(mixed) != 5 {
        return 19;
    }
    if font.measure_text_width("", 2) != 0 || font.measure_text_width(mixed, 1) != 30 || font.measure_text_width(mixed, 2) != 60 {
        return 20;
    }
    // Forward stepping: 0 -> 1 -> 2 -> 5 -> 8 -> 9
    if font.next_utf8_codepoint_end(mixed, 0) != 1 || font.next_utf8_codepoint_end(mixed, 1) != 2 {
        return 21;
    }
    if font.next_utf8_codepoint_end(mixed, 2) != 5 || font.next_utf8_codepoint_end(mixed, 5) != 8 || font.next_utf8_codepoint_end(mixed, 8) != 9 {
        return 22;
    }
    // Backward stepping: 9 -> 8 -> 5 -> 2 -> 1 -> 0
    if font.prev_utf8_codepoint_start(mixed, 9) != 8 || font.prev_utf8_codepoint_start(mixed, 8) != 5 {
        return 23;
    }
    if font.prev_utf8_codepoint_start(mixed, 5) != 2 || font.prev_utf8_codepoint_start(mixed, 2) != 1 || font.prev_utf8_codepoint_start(mixed, 1) != 0 {
        return 24;
    }

    // 4. Render "Hi世界!" at scale 1 and scale 2 on Surface: verify exactly 5 glyph cells
    var surf = raster.Surface.new(120, 40)!;
    let bg = raster.Color.rgb(10u8, 12u8, 16u8);
    let fg = raster.Color.rgb(240u8, 244u8, 250u8);
    surf.clear(bg)!;
    let surf_bounds = surf.bounds();
    raster.draw_text_scaled(surf~, 4, 4, mixed, fg, surf_bounds, 1)!;

    // Cell 0 ('H') at x=4..9, y=4..11: (4,4) set, (6,4) unset, (6,7) crossbar set
    if !surf.pixel(4, 4)!.eq(fg) || !surf.pixel(6, 4)!.eq(bg) || !surf.pixel(6, 7)!.eq(fg) {
        return 25;
    }
    // Cell 2 ('世') at x=16..21 -> single fallback box: top bar (16..20, 4) set, center (18, 7) set
    if !surf.pixel(16, 4)!.eq(fg) || !surf.pixel(20, 4)!.eq(fg) || !surf.pixel(18, 7)!.eq(fg) || !surf.pixel(17, 5)!.eq(bg) {
        return 26;
    }
    // Cell 3 ('界') at x=22..27 -> single fallback box
    if !surf.pixel(22, 4)!.eq(fg) || !surf.pixel(26, 10)!.eq(fg) {
        return 27;
    }
    // Cell 4 ('!') at x=28..33: center stem at x=30, y=4 set; x=28, y=4 bg; bottom dot (30, 10) set
    if !surf.pixel(30, 4)!.eq(fg) || !surf.pixel(28, 4)!.eq(bg) || !surf.pixel(30, 10)!.eq(fg) || !surf.pixel(30, 9)!.eq(bg) {
        return 28;
    }
    // Cell 5+ (x >= 34) must remain completely untouched background (proving 5 cells, not 9 bytes!)
    var x: i64 = 34;
    while x < 70 {
        var y: i64 = 4;
        while y < 12 {
            if !surf.pixel(x, y)!.eq(bg) {
                return 29;
            }
            y += 1;
        }
        x += 1;
    }

    // Scale 2 check: "A" at (4, 20) -> apex (col=2, row=0) fills 2x2 block at x=8..10, y=20..22
    raster.draw_text_scaled(surf~, 4, 20, "A", fg, surf_bounds, 2)!;
    if !surf.pixel(8, 20)!.eq(fg) || !surf.pixel(9, 21)!.eq(fg) || !surf.pixel(4, 20)!.eq(bg) {
        return 30;
    }
    // Crossbar row 4 at scale 2 fills y=28..30 across x=4..14
    if !surf.pixel(4, 28)!.eq(fg) || !surf.pixel(13, 29)!.eq(fg) || !surf.pixel(14, 28)!.eq(bg) {
        return 31;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_dirty_tracker_and_partial_dirty_rect_rasterization_dual_backend() {
    let dir = temp_dir("dirty-raster");
    let src = r#"
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_scene as scene;

fn build_40_cmd_scene() -> raster.PaintList {
    var list = raster.PaintList.new();
    // 1. Base background fill (cmd 1)
    list.fill_rect(layout.Rect.new(0, 0, 600, 360), raster.Color.rgb(20u8, 24u8, 32u8), false);

    // 2. 12 grid cards (4 cols x 3 rows), each with FillRect + StrokeRect + DrawText = 36 cmds (cmds 2..37)
    var row: i64 = 0;
    while row < 3 {
        var col: i64 = 0;
        while col < 4 {
            let cx = 20 + col * 140;
            let cy = 20 + row * 105;
            let card = layout.Rect.new(cx, cy, 120, 85);
            let r_ch = u8(40 + col * 25);
            let g_ch = u8(55 + row * 35);
            let b_ch = u8(90 + (row + col) * 15);
            list.fill_rect(card, raster.Color.rgb(r_ch, g_ch, b_ch), false);
            list.stroke_rect(card, raster.Color.rgb(180u8, 190u8, 210u8), 2, false);
            list.draw_text_bytes(
                layout.Rect.new(cx + 8, cy + 12, 100, 12),
                "Card-OK",
                raster.Color.rgb(245u8, 248u8, 255u8),
            );
            col += 1;
        }
        row += 1;
    }

    // 3. Clipped banner + focus ring (3 draw cmds => total 40 draw commands!)
    list.push_clip(layout.Rect.new(100, 80, 260, 180));
    list.fill_rect(layout.Rect.new(140, 110, 180, 40), raster.Color.rgb(45u8, 120u8, 220u8), false);
    list.draw_text_bytes(layout.Rect.new(150, 124, 150, 12), "DirtyRect", raster.Color.rgb(255u8, 255u8, 255u8));
    list.focus_ring(layout.Rect.new(138, 108, 184, 44), raster.Color.rgb(255u8, 200u8, 40u8), 2);
    list.pop_clip();
    return list;
}

fn main() -> i32!raster.Error {
    // 1. DirtyTracker unit behavior
    var tracker = scene.DirtyTracker.new();
    if tracker.is_dirty() || tracker.generation() != 0 {
        return 1;
    }
    tracker.mark_dirty(layout.Rect.new(10, 10, 0, 20));
    if tracker.is_dirty() || tracker.generation() != 0 {
        return 2;
    }
    tracker.mark_dirty(layout.Rect.new(150, 115, 90, 60));
    tracker.mark_dirty(layout.Rect.new(210, 140, 120, 70));
    if !tracker.is_dirty() || tracker.generation() != 2 {
        return 3;
    }
    let union_r = tracker.dirty_rect();
    if union_r.x != 150 || union_r.y != 115 || union_r.width != 180 || union_r.height != 95 {
        return 4;
    }
    // Mark a rect extending past surface bounds and verify take_clamped clamps it cleanly
    tracker.mark_dirty(layout.Rect.new(-20, 115, 40, 20));
    let surf_bounds = layout.Rect.new(0, 0, 600, 360);
    let clamped_opt = tracker.take_clamped(surf_bounds);
    if tracker.is_dirty() {
        return 5;
    }
    var dirty = layout.Rect.empty();
    clamped_opt match {
        Option.Some(r) => { dirty = r; }
        Option.None() => { return 6; }
    };
    if dirty.x != 0 || dirty.y != 115 || dirty.width != 330 || dirty.height != 95 {
        return 7;
    }

    // Now test a tight interior dirty region over 600x360 with 40 draw commands
    tracker.mark_dirty(layout.Rect.new(155, 120, 150, 100));
    var sub_dirty = layout.Rect.empty();
    tracker.take_clamped(surf_bounds) match {
        Option.Some(r) => { sub_dirty = r; }
        Option.None() => { return 8; }
    };

    let list = build_40_cmd_scene();
    var full_surf = raster.Surface.new(600, 360)!;
    var partial_surf = raster.Surface.new(600, 360)!;
    let sentinel = raster.Color.rgb(255u8, 0u8, 255u8);
    partial_surf.clear(sentinel)!;

    let _ = raster.rasterize_paint_list(full_surf~, list^)!;
    let executed = raster.rasterize_dirty(partial_surf~, list.commands(), sub_dirty)!;

    // Must execute some commands, and strictly fewer than the 40 total draw commands!
    if executed <= 0 || executed >= 40 {
        return 9;
    }

    // Verify EVERY pixel on the 600x360 surface:
    // - Inside sub_dirty: must match full_surf pixel-for-pixel!
    // - Outside sub_dirty: must remain untouched sentinel (255, 0, 255, 255)!
    var y: i64 = 0;
    while y < 360 {
        var x: i64 = 0;
        while x < 600 {
            let p_part = partial_surf.pixel(x, y)!;
            if sub_dirty.contains(x, y) {
                let p_full = full_surf.pixel(x, y)!;
                if !p_part.eq(p_full) {
                    return 10;
                }
            } else {
                if !p_part.eq(sentinel) {
                    return 11;
                }
            }
            x += 1;
        }
        y += 1;
    }

    // Verify mark_full + take_dirty covers the entire surface
    tracker.mark_full(600, 360);
    tracker.take_dirty() match {
        Option.Some(r) => {
            if r.x != 0 || r.y != 0 || r.width != 600 || r.height != 360 {
                return 12;
            }
        }
        Option.None() => { return 13; }
    };
    if tracker.is_dirty() {
        return 14;
    }

    // Verify unbalanced PopClip in rasterize_dirty fails with Error.Invalid
    var bad = raster.PaintList.new();
    bad.pop_clip();
    var got_err = false;
    raster.rasterize_dirty(partial_surf~, bad.commands(), sub_dirty) match {
        .ok(_) => {}
        .err(e) => {
            e match {
                raster.Error.Invalid() => { got_err = true; }
                _ => {}
            }
        }
    };
    if !got_err {
        return 15;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_zorder_cache_caching_mutation_reverse_hit_and_validation_dual_backend() {
    let dir = temp_dir("zorder-cache");
    let src = r#"
import std.ui_scene as scene;

fn main() -> i32 {
    var cache = scene.ZOrderCache.new();
    if !cache.is_empty() || cache.len() != 0 || cache.sort_runs() != 0 {
        return 1;
    }

    // Reject negative IDs
    if cache.register(-1, 0) || cache.register(-42, 10) {
        return 2;
    }

    // Register 5 widgets with mixed Z-orders and ties
    if !cache.register(10, 20) || !cache.register(20, 5) || !cache.register(30, 20) || !cache.register(40, -10) || !cache.register(50, 5) {
        return 3;
    }
    // Reject duplicate ID
    if cache.register(10, 99) || cache.register(40, -10) {
        return 4;
    }
    if cache.len() != 5 || !cache.is_dirty() {
        return 5;
    }

    // Call draw_order() 5 times -> must sort EXACTLY ONCE!
    var iter: i64 = 0;
    while iter < 5 {
        let ord = cache.draw_order();
        if ord.len() != 5 {
            return 6;
        }
        // Expected ascending (z_order, mount_index):
        // (40, -10), (20, 5, m=1), (50, 5, m=4), (10, 20, m=0), (30, 20, m=2)
        if ord[0] != 40 || ord[1] != 20 || ord[2] != 50 || ord[3] != 10 || ord[4] != 30 {
            return 7;
        }
        iter += 1;
    }
    if cache.sort_runs() != 1 || cache.is_dirty() {
        return 8;
    }

    // Reverse hit_order_at traversal must not re-sort
    if cache.hit_order_at(0) != 30 || cache.hit_order_at(1) != 10 || cache.hit_order_at(2) != 50 || cache.hit_order_at(3) != 20 || cache.hit_order_at(4) != 40 {
        return 9;
    }
    if cache.hit_order_at(-1) != -1 || cache.hit_order_at(5) != -1 {
        return 10;
    }
    if cache.sort_runs() != 1 {
        return 11;
    }

    // Setting the same z_order is a no-op (no dirty flag, no re-sort)
    if !cache.set_z_order(20, 5) || cache.is_dirty() {
        return 12;
    }
    // Unknown ID returns false
    if cache.set_z_order(999, 1) || cache.unregister(999) {
        return 13;
    }

    // Mutate Z-order of 40 from -10 to 100 -> triggers exactly 1 new sort (sort_runs == 2)
    if !cache.set_z_order(40, 100) || !cache.is_dirty() {
        return 14;
    }
    let ord2 = cache.draw_order();
    if ord2[0] != 20 || ord2[1] != 50 || ord2[2] != 10 || ord2[3] != 30 || ord2[4] != 40 {
        return 16;
    }
    if cache.sort_runs() != 2 {
        return 15;
    }
    if cache.hit_order_at(0) != 40 || cache.hit_order_at(1) != 30 || cache.hit_order_at(2) != 10 || cache.hit_order_at(3) != 50 || cache.hit_order_at(4) != 20 {
        return 17;
    }

    // Unregister widget 10 -> next draw_order reflects removal and keeps mount_index stability
    if !cache.unregister(10) || cache.len() != 4 {
        return 18;
    }
    let ord3 = cache.draw_order();
    if ord3.len() != 4 || ord3[0] != 20 || ord3[1] != 50 || ord3[2] != 30 || ord3[3] != 40 {
        return 20;
    }
    if cache.sort_runs() != 3 {
        return 19;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_utf8_text_buffer_editing_selection_and_multibyte_boundaries_dual_backend() {
    let dir = temp_dir("utf8-text-buffer");
    let src = r#"
import std.ui_scene as scene;

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() {
        return false;
    }
    var i: i64 = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    return true;
}

fn main() -> i32 {
    var buf = scene.Utf8TextBuffer.new();
    if buf.len_bytes() != 0 || buf.len_chars() != 0 || buf.cursor_byte() != 0 || buf.has_selection() {
        return 1;
    }
    if buf.backspace() || buf.delete_forward() {
        return 2;
    }

    // Insert "ab世c界" (5 codepoints, 9 UTF-8 bytes)
    buf.insert_bytes("ab世c界");
    if buf.len_chars() != 5 || buf.len_bytes() != 9 || buf.cursor_byte() != 9 || buf.has_selection() {
        return 3;
    }

    // move_left(false) steps by 3 bytes over '界' (never mid-codepoint!)
    buf.move_left(false);
    if buf.cursor_byte() != 6 || buf.has_selection() {
        return 4;
    }

    // First backspace deletes 'c' (1 byte) -> "ab世界"
    if !buf.backspace() {
        return 5;
    }
    if buf.len_bytes() != 8 || buf.len_chars() != 4 || buf.cursor_byte() != 5 || !bytes_eq(buf.as_bytes(), "ab世界") {
        return 6;
    }

    // Second backspace deletes '世' (3 bytes cleanly!) -> "ab界"
    if !buf.backspace() {
        return 7;
    }
    if buf.len_bytes() != 5 || buf.len_chars() != 3 || buf.cursor_byte() != 2 || !bytes_eq(buf.as_bytes(), "ab界") {
        return 8;
    }

    // delete_forward deletes '界' (3 bytes cleanly!) -> "ab"
    if !buf.delete_forward() {
        return 9;
    }
    if buf.len_bytes() != 2 || buf.len_chars() != 2 || buf.cursor_byte() != 2 || !bytes_eq(buf.as_bytes(), "ab") {
        return 10;
    }

    // select_all + insert_bytes("ZIL") replaces cleanly
    buf.select_all();
    if !buf.has_selection() || buf.anchor_byte() != 0 || buf.cursor_byte() != 2 {
        return 11;
    }
    buf.insert_bytes("ZIL");
    if buf.has_selection() || buf.len_bytes() != 3 || buf.len_chars() != 3 || buf.cursor_byte() != 3 || !bytes_eq(buf.as_bytes(), "ZIL") {
        return 12;
    }

    // Extended selection + partial replacement + home/end navigation
    buf.move_home(false);
    if buf.cursor_byte() != 0 || buf.has_selection() {
        return 13;
    }
    buf.move_right(true);
    if !buf.has_selection() || buf.cursor_byte() != 1 || buf.anchor_byte() != 0 {
        return 14;
    }
    buf.insert_bytes("世");
    if !bytes_eq(buf.as_bytes(), "世IL") || buf.len_chars() != 3 || buf.len_bytes() != 5 || buf.cursor_byte() != 3 {
        return 15;
    }
    buf.move_end(false);
    if buf.cursor_byte() != 5 || buf.has_selection() {
        return 16;
    }

    // from_bytes filters malformed UTF-8 bytes cleanly while preserving valid scalars
    let raw = [65u8, 255u8, 228u8, 184u8, 150u8, 128u8, 66u8];
    var from_raw = scene.Utf8TextBuffer.from_bytes(raw[..]^ );
    if !bytes_eq(from_raw.as_bytes(), "A世B") || from_raw.len_chars() != 3 || from_raw.cursor_byte() != 5 {
        return 17;
    }
    from_raw.clear();
    if from_raw.len_bytes() != 0 || from_raw.cursor_byte() != 0 || from_raw.has_selection() {
        return 18;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_theme_dark_and_light_panel_rendering_integration_dual_backend() {
    let dir = temp_dir("theme-panel");
    let src = r#"
import std.ui_font as font;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_scene as scene;

fn paint_themed_panel(theme: scene.Theme, surf: raster.Surface~) -> u64!raster.Error {
    var list = raster.PaintList.new();
    let full = surf.bounds();
    list.fill_rect(full, theme.bg, false);

    let panel = layout.Rect.new(theme.padding, theme.padding, full.width - theme.padding * 2, full.height - theme.padding * 2);
    list.fill_rect(panel, theme.surface, false);
    list.stroke_rect(panel, theme.border, 1, false);

    let header = layout.Rect.new(panel.x + theme.gap, panel.y + theme.gap, panel.width - theme.gap * 2, 24);
    list.fill_rect(header, theme.surface_alt, false);

    let badge = layout.Rect.new(panel.x + theme.gap, header.bottom() + theme.gap, 60, 20);
    list.fill_rect(badge, theme.accent, false);
    list.focus_ring(badge, theme.border_focus, 1);

    let _ = raster.rasterize_paint_list(surf, list^)!;

    // Render crisp heading and caption via ui_font + draw_text_scaled
    raster.draw_text_scaled(
        surf,
        header.x + 4,
        header.y + 4,
        "ZUI Panel",
        theme.text,
        header,
        theme.font_scale,
    )!;
    raster.draw_text_scaled(
        surf,
        badge.right() + theme.gap,
        badge.y + 6,
        "Ready",
        theme.text_muted,
        panel,
        theme.font_scale,
    )!;
    return surf.checksum();
}

fn main() -> i32!raster.Error {
    let dark = scene.Theme.dark();
    let light = scene.Theme.light();

    // Contrast invariants between dark and light themes
    if dark.bg.r >= light.bg.r || dark.text.r <= light.text.r {
        return 1;
    }
    if dark.padding <= 0 || dark.gap <= 0 || dark.font_scale < 1 || light.font_scale < 1 {
        return 2;
    }
    if font.measure_text_width("ZUI Panel", dark.font_scale) != 54 {
        return 3;
    }

    var dark_surf = raster.Surface.new(220, 110)!;
    var light_surf = raster.Surface.new(220, 110)!;

    let dark_sum = paint_themed_panel(dark, dark_surf~)!;
    let light_sum = paint_themed_panel(light, light_surf~)!;
    if dark_sum == 0u64 || light_sum == 0u64 || dark_sum == light_sum {
        return 4;
    }

    // Verify exact theme token colors landed at expected regions
    if !dark_surf.pixel(2, 2)!.eq(dark.bg) || !light_surf.pixel(2, 2)!.eq(light.bg) {
        return 5;
    }
    // Panel border pixel at (padding, padding)
    if !dark_surf.pixel(dark.padding, dark.padding)!.eq(dark.border) || !light_surf.pixel(light.padding, light.padding)!.eq(light.border) {
        return 6;
    }
    // Panel surface interior at (padding + 2, padding + 2)
    if !dark_surf.pixel(dark.padding + 2, dark.padding + 2)!.eq(dark.surface) || !light_surf.pixel(light.padding + 2, light.padding + 2)!.eq(light.surface) {
        return 7;
    }
    // Heading 'Z' top bar starts at (padding + gap + 4, padding + gap + 4)
    let tx = dark.padding + dark.gap + 4;
    let ty = dark.padding + dark.gap + 4;
    if !dark_surf.pixel(tx, ty)!.eq(dark.text) || !light_surf.pixel(tx, ty)!.eq(light.text) {
        return 8;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_dirty_tracker_extreme_bounds_no_truncation_or_overflow_dual_backend() {
    let dir = temp_dir("dirty-extreme-bounds");
    let src = r#"
import std.ui_layout as layout;
import std.ui_scene as scene;

fn main() -> i32 {
    let surf_bounds = layout.Rect { x: 0, y: 0, width: 600, height: 360 };

    // 1. Exact counterexample: i32::MIN off-screen rect merged with mark_full(600, 360)
    //    must preserve the entire [0, 600) x [0, 360) dirty region when clamped.
    var tracker = scene.DirtyTracker.new();
    tracker.mark_dirty(layout.Rect { x: -2147483648, y: 0, width: 1, height: 10 });
    tracker.mark_full(600, 360);
    if !tracker.is_dirty() || tracker.generation() != 2 {
        return 1;
    }
    let raw_union = tracker.dirty_rect();
    if raw_union.x != -2147483648 || raw_union.y != 0 || raw_union.width != 2147484248 || raw_union.height != 360 {
        return 2;
    }
    tracker.take_clamped(surf_bounds) match {
        Option.Some(clamped) => {
            if clamped.x != 0 || clamped.y != 0 || clamped.width != 600 || clamped.height != 360 {
                return 3;
            }
        }
        Option.None() => {
            return 4;
        }
    };
    if tracker.is_dirty() {
        return 5;
    }

    // 2. Partial interior merge with negative i32::MIN anchor -> clips cleanly to [0, 300) x [0, 170)
    tracker.mark_dirty(layout.Rect { x: -2147483648, y: -2147483648, width: 5, height: 5 });
    tracker.mark_dirty(layout.Rect { x: 100, y: 50, width: 200, height: 120 });
    tracker.take_clamped(surf_bounds) match {
        Option.Some(clamped) => {
            if clamped.x != 0 || clamped.y != 0 || clamped.width != 300 || clamped.height != 170 {
                return 6;
            }
        }
        Option.None() => {
            return 7;
        }
    };

    // 3. Extreme i64::MIN / i64::MAX coordinates without signed overflow or negative spans
    let i64_max: i64 = 9223372036854775807;
    let i64_min: i64 = -9223372036854775807 - 1;
    tracker.mark_dirty(layout.Rect { x: i64_min, y: i64_min, width: 10, height: 10 });
    tracker.mark_dirty(layout.Rect { x: i64_max - 5, y: i64_max - 5, width: 100, height: 100 });
    let sat_rect = tracker.dirty_rect();
    if sat_rect.x != i64_min || sat_rect.y != i64_min || sat_rect.width != i64_max || sat_rect.height != i64_max {
        return 8;
    }
    tracker.take_clamped(surf_bounds) match {
        Option.Some(clamped) => {
            if clamped.x != 0 || clamped.y != 0 || clamped.width != 600 || clamped.height != 360 {
                return 9;
            }
        }
        Option.None() => {
            return 10;
        }
    };

    // 4. Degenerate i64::MAX origin (cannot advance past i64::MAX) is safely ignored
    tracker.mark_dirty(layout.Rect { x: i64_max, y: 0, width: 10, height: 10 });
    if tracker.is_dirty() {
        return 11;
    }

    // 5. Completely off-screen dirty rect clears tracker and returns None from take_clamped
    tracker.mark_dirty(layout.Rect { x: -1000, y: -500, width: 200, height: 200 });
    tracker.take_clamped(surf_bounds) match {
        Option.Some(_) => {
            return 12;
        }
        Option.None() => {}
    };
    if tracker.is_dirty() {
        return 13;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
