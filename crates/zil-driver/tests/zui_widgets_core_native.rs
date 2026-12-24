//! Dual-backend (`clang-o0`, `clang-o2`, and `llvmapi-o0`/`llvmapi-o2` when
//! `llvm-api` is enabled) native integration tests for ZUI core stdlib
//! infrastructure:
//! - `std.ui_layout` (`Insets`, `Align`, `FlexAxis`, `FlexItem`, `layout_flex`,
//!   `Rect` methods, `ScrollViewport`, `compute_scrollbar_thumb`)
//! - `std.ui_raster` (`Surface`, `PaintList`, `PaintCmd`, nested `PushClip`/`PopClip`,
//!   exact pixel bounds, stride padding preservation, deterministic checksums)
//! - `std.ui_input` (`KeyCode`, `Modifiers`, `InputEvent`, clip/z-order `hit_test`,
//!   `FocusManager` Tab / Shift+Tab / pointer transfer / blur / unregister)
//! - `std.ui_widget` (`UiWidget<@w>`, `dyn UiWidget<@w>@w`, `#UiWidget<@w>^`,
//!   `(dyn Fn^() -> void)@w`, `ButtonWidget`, `CheckboxWidget`, `TextInputWidget`,
//!   `ListViewWidget`, `WidgetHost<@w>` lifecycle `mounted == unmounted`, and
//!   cooperative multi-task integration inside `serial @w { ... }`).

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
    let dir = std::env::temp_dir().join(format!(
        "zil-zui-widgets-core-{name}-{}-{seq}",
        std::process::id()
    ));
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
fn zui_flex_layout_insets_align_scroll_viewport_and_clip_dual_backend() {
    let dir = temp_dir("flex-layout");
    let src = r#"
import std.ui_layout as layout;

fn main() -> i32!layout.Error {
    // 1. Rect methods: inset, intersect, contains, right, bottom, is_empty
    let outer = layout.Rect.new(10, 20, 320, 140);
    if !outer.is_valid() || outer.is_empty() || outer.right() != 330 || outer.bottom() != 160 {
        return 1;
    }
    let padded = outer.inset(layout.Insets.symmetric(10, 20))!;
    if padded.x != 20 || padded.y != 40 || padded.width != 300 || padded.height != 100 {
        return 2;
    }
    if !padded.contains(20, 40) || !padded.contains(319, 139) || padded.contains(320, 139) {
        return 3;
    }
    let clipped = padded.intersect(layout.Rect.new(300, 30, 50, 40))!;
    if clipped.x != 300 || clipped.y != 40 || clipped.width != 20 || clipped.height != 30 {
        return 4;
    }
    let clamped_empty = layout.Rect.new(5, 5, 10, 10).inset(layout.Insets.all(20))!;
    if !clamped_empty.is_empty() || clamped_empty.x != 15 || clamped_empty.y != 15 {
        return 5;
    }

    // 2. FlexAxis.Row with proportional grow (1:2), cap redistribution, gap, cross Align.Center
    let row_items = [
        layout.FlexItem.fixed_with_cross(40, 20),
        layout.FlexItem.flexible(20, 60, 1, 20).with_cross(40),
        layout.FlexItem.flexible(20, 300, 2, 20).with_cross(50),
    ];
    var row_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()];
    // padded.width = 300, 2 gaps of 10 => available = 280
    // fixed=40, base1=20, base2=20 => spare=200; grow 1:2 -> item1 capped at 60 (+40), item2 gets +160 => 180
    layout.layout_flex(
        padded,
        layout.FlexAxis.Row,
        row_items[..]^,
        10,
        layout.Align.Start,
        layout.Align.Center,
        row_out[..]~,
    )!;
    if row_out[0].x != 20 || row_out[0].width != 40 || row_out[0].y != 80 || row_out[0].height != 20 {
        return 10;
    }
    if row_out[1].x != 70 || row_out[1].width != 60 || row_out[1].y != 70 || row_out[1].height != 40 {
        return 11;
    }
    if row_out[2].x != 140 || row_out[2].width != 180 || row_out[2].y != 65 || row_out[2].height != 50 {
        return 12;
    }

    // 3. FlexAxis.Column with Align.End main alignment & Align.End cross alignment
    let col_items = [
        layout.FlexItem.fixed_with_cross(20, 50),
        layout.FlexItem.fixed_with_cross(30, 80),
    ];
    var col_out = [layout.Rect.empty(), layout.Rect.empty()];
    // padded.height = 100, gap = 10 => available = 90, used = 50, leftover = 40
    layout.layout_flex(
        padded,
        layout.FlexAxis.Column,
        col_items[..]^,
        10,
        layout.Align.End,
        layout.Align.End,
        col_out[..]~,
    )!;
    if col_out[0].y != 80 || col_out[0].height != 20 || col_out[0].x != 270 || col_out[0].width != 50 {
        return 13;
    }
    if col_out[1].y != 110 || col_out[1].height != 30 || col_out[1].x != 240 || col_out[1].width != 80 {
        return 14;
    }

    // 4. Basis shrinkage when sum(basis) > available >= sum(min)
    let shrink_items = [
        layout.FlexItem.flexible(20, 100, 0, 80),
        layout.FlexItem.flexible(20, 100, 0, 80),
    ];
    var shrink_out = [layout.Rect.empty(), layout.Rect.empty()];
    layout.layout_flex(
        layout.Rect.new(0, 0, 100, 30),
        layout.FlexAxis.Row,
        shrink_items[..]^,
        0,
        layout.Align.Start,
        layout.Align.Stretch,
        shrink_out[..]~,
    )!;
    if shrink_out[0].width != 50 || shrink_out[1].width != 50 || shrink_out[1].x != 50 || shrink_out[0].height != 30 {
        return 15;
    }

    // 5. ScrollViewport & compute_scrollbar_thumb
    var vp = layout.ScrollViewport.new(layout.Rect.new(0, 40, 200, 120), 2400, -50)!;
    if vp.scroll_y != 0 || vp.max_scroll_y != 2280 {
        return 20;
    }
    let (f0, l0) = vp.visible_range(24, 100);
    if f0 != 0 || l0 != 5 {
        return 21;
    }
    let _ = vp.scroll_by(500);
    if vp.scroll_y != 500 {
        return 22;
    }
    let (f1, l1) = vp.visible_range(24, 100);
    if f1 != 20 || l1 != 26 {
        return 23;
    }
    let row21 = vp.item_rect(21, 24);
    if row21.x != 0 || row21.y != 44 || row21.width != 200 || row21.height != 24 {
        return 24;
    }

    let track = layout.Rect.new(200, 40, 12, 120);
    let thumb_top = layout.compute_scrollbar_thumb(track, 120, 2400, 0, 20)!;
    let thumb_bot = layout.compute_scrollbar_thumb(track, 120, 2400, 2280, 20)!;
    if thumb_top.height != 20 || thumb_top.y != 40 {
        return 25;
    }
    if thumb_bot.height != 20 || thumb_bot.y != 140 {
        return 26;
    }

    // 6. Error propagation checks (bad gap, bad output len)
    var mut_bad_out = [layout.Rect.empty()];
    var rejected_output = false;
    layout.layout_flex(
        padded,
        layout.FlexAxis.Row,
        col_items[..]^,
        0,
        layout.Align.Start,
        layout.Align.Stretch,
        mut_bad_out[..]~,
    ) match {
        .ok(_) => {}
        .err(e) => {
            e match {
                layout.Error.Output() => { rejected_output = true; }
                _ => {}
            }
        }
    };
    if !rejected_output {
        return 27;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_paint_list_nested_clip_stack_rasterization_and_checksum_dual_backend() {
    let dir = temp_dir("paint-clip");
    let src = r#"
import std.ui_layout as layout;
import std.ui_raster as raster;

fn build_scene(label: [u8]^) -> raster.PaintList {
    var list = raster.PaintList.new();
    // Base fill: dark gray
    list.fill_rect(layout.Rect.new(0, 0, 64, 48), raster.Color.rgb(10u8, 20u8, 30u8), false);

    // Outer clip: [8..48) x [6..38)
    list.push_clip(layout.Rect.new(8, 6, 40, 32));
    // Fill larger than outer clip -> must stay inside [8..48) x [6..38)
    list.fill_rect(layout.Rect.new(0, 0, 64, 48), raster.Color.rgb(40u8, 60u8, 80u8), false);

    // Nested inner clip: [16..36) x [12..30) (strict subset of outer)
    list.push_clip(layout.Rect.new(16, 12, 20, 18));
    // Fill larger than inner clip -> must stay inside [16..36) x [12..30)
    list.fill_rect(layout.Rect.new(10, 8, 40, 30), raster.Color.rgb(180u8, 50u8, 60u8), false);
    list.stroke_rect(layout.Rect.new(16, 12, 20, 18), raster.Color.rgb(255u8, 255u8, 255u8), 1, false);
    list.draw_text_bytes(layout.Rect.new(18, 15, 24, 10), label, raster.Color.rgb(250u8, 240u8, 120u8));
    list.focus_ring(layout.Rect.new(14, 10, 24, 22), raster.Color.rgb(255u8, 200u8, 0u8), 2);
    list.pop_clip();

    // After popping inner clip, outer clip [8..48) x [6..38) is active again.
    // Draw near bottom-right of outer clip extending outside outer clip.
    list.fill_rect(layout.Rect.new(44, 34, 10, 10), raster.Color.rgb(0u8, 200u8, 100u8), false);
    list.pop_clip();
    return list;
}

fn main() -> i32!raster.Error {
    var surf1 = raster.Surface.new(64, 48)!;
    var surf2 = raster.Surface.new(64, 48)!;
    var surf3 = raster.Surface.new(64, 48)!;

    let scene_a = build_scene("ZIL");
    let scene_b = build_scene("ZUI");

    let sum1 = raster.rasterize_paint_list(surf1~, scene_a^)!;
    let sum2 = raster.rasterize_paint_list(surf2~, scene_a^)!;
    let sum3 = raster.rasterize_paint_list(surf3~, scene_b^)!;

    // Deterministic checksum invariant: identical command streams produce identical hashes.
    if sum1 == 0u64 || sum1 != sum2 || sum1 != surf1.checksum() {
        return 1;
    }
    // Text difference must change rendered pixels & checksum.
    if sum1 == sum3 {
        return 2;
    }

    // Outside outer clip [8..48) x [6..38) must remain base color (10,20,30,255).
    let base = raster.Color.rgb(10u8, 20u8, 30u8);
    if !surf1.pixel(7, 6)!.eq(base) || !surf1.pixel(8, 5)!.eq(base) || !surf1.pixel(48, 37)!.eq(base) || !surf1.pixel(47, 38)!.eq(base) {
        return 3;
    }

    // Inside outer clip but outside inner clip [16..36) x [12..30) must be outer fill (40,60,80,255)
    // and NEVER touched by the inner FillRect or FocusRing!
    let outer_c = raster.Color.rgb(40u8, 60u8, 80u8);
    if !surf1.pixel(8, 6)!.eq(outer_c) || !surf1.pixel(15, 12)!.eq(outer_c) || !surf1.pixel(16, 11)!.eq(outer_c) || !surf1.pixel(36, 15)!.eq(outer_c) {
        return 4;
    }

    // Inside inner clip border: StrokeRect drew white (255,255,255,255) at (16,12), then FocusRing clipped at (16,12)
    // Wait: FocusRing on (14,10,24,22) has 2px edges at x=14..16,36..38 and y=10..12,30..32 -> outside [16..36)x[12..30),
    // so inner border pixel (16,12) MUST be exact white (255,255,255,255) and interior (17,13) MUST be (180,50,60,255)!
    if !surf1.pixel(16, 12)!.eq(raster.Color.rgb(255u8, 255u8, 255u8)) {
        return 5;
    }
    if !surf1.pixel(17, 13)!.eq(raster.Color.rgb(180u8, 50u8, 60u8)) {
        return 6;
    }

    // After popping inner clip, green fill at (44,34,10,10) must be clipped to [44..48) x [34..38).
    let green = raster.Color.rgb(0u8, 200u8, 100u8);
    if !surf1.pixel(44, 34)!.eq(green) || !surf1.pixel(47, 37)!.eq(green) || !surf1.pixel(48, 37)!.eq(base) || !surf1.pixel(47, 38)!.eq(base) {
        return 7;
    }

    // Unbalanced PopClip must fail with Error.Invalid.
    var bad_pop = raster.PaintList.new();
    bad_pop.pop_clip();
    var pop_err = false;
    raster.rasterize_paint_list(surf1~, bad_pop^) match {
        .ok(_) => {}
        .err(e) => {
            e match {
                raster.Error.Invalid() => { pop_err = true; }
                _ => {}
            }
        }
    };
    if !pop_err {
        return 8;
    }

    // Unclosed PushClip must fail with Error.Invalid.
    var bad_push = raster.PaintList.new();
    bad_push.push_clip(layout.Rect.new(0, 0, 10, 10));
    var push_err = false;
    raster.rasterize_paint_list(surf1~, bad_push^) match {
        .ok(_) => {}
        .err(e) => {
            e match {
                raster.Error.Invalid() => { push_err = true; }
                _ => {}
            }
        }
    };
    if !push_err {
        return 9;
    }

    // Raw framebuffer with padded stride must never clobber row padding bytes.
    var raw: Vec<u8> = Vec.new();
    var k: i64 = 0;
    // 4x2 pixels with stride=20 (4 bytes padding per row) => 40 bytes
    while k < 40 {
        raw.push(0u8);
        k += 1;
    }
    raw.at_mut(16).* = 77u8;
    raw.at_mut(17).* = 88u8;
    raw.at_mut(36).* = 99u8;
    var small = raster.PaintList.new();
    small.fill_rect(layout.Rect.new(0, 0, 4, 2), raster.Color.rgb(12u8, 34u8, 56u8), false);
    let raw_sum = raster.rasterize_paint_list_into(raw.as_mut_slice(), 4, 2, 20, small^)!;
    if raw_sum == 0u64 || raw.at(16).* != 77u8 || raw.at(17).* != 88u8 || raw.at(36).* != 99u8 {
        return 10;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_focus_manager_and_clip_zorder_hit_test_dual_backend() {
    let dir = temp_dir("focus-hit");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;

fn expect_some(opt: Option<i64>, expected: i64) -> bool {
    return opt match {
        Option.Some(v) => v == expected,
        Option.None() => false,
    };
}

fn expect_none(opt: Option<i64>) -> bool {
    return opt match {
        Option.Some(_) => false,
        Option.None() => true,
    };
}

fn main() -> i32 {
    // 1. FocusManager registration, Tab / Shift+Tab, set_focus, blur, unregister, change counter
    var fm = input.FocusManager.new();
    if !fm.register(10) || !fm.register(20) || !fm.register(30) {
        return 1;
    }
    if fm.register(20) || fm.len() != 3 || fm.change_count() != 0 {
        return 2;
    }
    if !expect_none(fm.focused_id()) {
        return 3;
    }

    // Tab forward: None -> 10 -> 20 -> 30 -> 10
    if !expect_some(fm.focus_next(), 10) || !fm.is_focused(10) || fm.change_count() != 1 {
        return 4;
    }
    if !fm.handle_key(input.KeyCode.Tab(), input.Modifiers.none()) || !fm.is_focused(20) || fm.change_count() != 2 {
        return 5;
    }
    if !expect_some(fm.focus_next(), 30) || fm.change_count() != 3 {
        return 6;
    }
    if !expect_some(fm.focus_next(), 10) || fm.change_count() != 4 {
        return 7;
    }

    // Shift+Tab backward: 10 -> 30 -> 20
    if !fm.handle_key(input.KeyCode.Tab(), input.Modifiers.shift_only()) || !fm.is_focused(30) || fm.change_count() != 5 {
        return 8;
    }
    if !expect_some(fm.focus_prev(), 20) || fm.change_count() != 6 {
        return 9;
    }

    // Redundant set_focus does not increment change_count; unregistered returns false.
    if fm.set_focus(20) || fm.set_focus(999) || fm.change_count() != 6 {
        return 10;
    }
    if !fm.set_focus(10) || fm.change_count() != 7 {
        return 11;
    }
    if !fm.blur() || !expect_none(fm.focused_id()) || fm.change_count() != 8 {
        return 12;
    }
    if fm.blur() || fm.change_count() != 8 {
        return 13;
    }

    // Unregister currently focused widget blurs and removes from tab order.
    if !fm.set_focus(20) || fm.change_count() != 9 {
        return 14;
    }
    if !fm.unregister(20) || !expect_none(fm.focused_id()) || fm.change_count() != 10 || fm.len() != 2 {
        return 15;
    }
    if !expect_some(fm.focus_next(), 10) || !expect_some(fm.focus_next(), 30) {
        return 16;
    }

    // 2. Clip-aware, z-order-aware hit_test
    let full_clip = layout.Rect.new(0, 0, 200, 200);
    let small_clip = layout.Rect.new(0, 0, 50, 50);
    let regions = [
        // High z-order overlay (id=100), clipped to [0..50)x[0..50)
        input.HitRegion.new(100, layout.Rect.new(10, 10, 100, 100), small_clip, 10),
        // Base panel (id=101), lower z-order, full clip
        input.HitRegion.new(101, layout.Rect.new(0, 0, 150, 150), full_clip, 1),
        // Disabled top-most region (id=102) -> must be ignored
        input.HitRegion {
            widget_id: 102,
            bounds: layout.Rect.new(0, 0, 200, 200),
            clip: full_clip,
            z_order: 99,
            enabled: false,
        },
        // Sibling panel at same z-order=1 later in paint order (id=103)
        input.HitRegion.new(103, layout.Rect.new(80, 80, 60, 60), full_clip, 1),
    ];

    // Inside both 100's bounds & clip: z=10 beats z=1
    if !expect_some(input.hit_test(regions[..]^, 25, 25), 100) {
        return 20;
    }
    // Inside 100's bounds (60, 60) but OUTSIDE 100's clip [0..50): falls through to 101!
    if !expect_some(input.hit_test(regions[..]^, 60, 60), 101) {
        return 21;
    }
    // Inside both 101 and 103 (same z=1): later-painted 103 wins!
    if !expect_some(input.hit_test(regions[..]^, 90, 90), 103) {
        return 22;
    }
    // Outside all enabled regions
    if !expect_none(input.hit_test(regions[..]^, 180, 180)) {
        return 23;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_lifecycle_standard_widgets_and_serial_scope_dual_backend() {
    let dir = temp_dir("widget-host-serial");
    let src = r#"
import std.task;
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_widget as widget;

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

fn rasterize_to_checksum<@w>(host: widget.WidgetHost<@w>^, width: i64, height: i64) -> u64!raster.Error {
    var surf = raster.Surface.new(width, height)!;
    return raster.rasterize_paint_list(surf~, host.paint_list^);
}

fn run_host_end_to_end() -> i32 {
    var mounted_total: i64 = 0;
    var unmounted_total: i64 = 0;
    var cb_clicks: i64 = 0;
    var cb_toggles: i64 = 0;
    var frame_checksum_1: u64 = 0u64;
    var frame_checksum_2: u64 = 0u64;

    w: {
        let click_counter = Cell.new(0i64)@w;
        let toggle_counter = Cell.new(0i64)@w;

        let on_btn: (dyn Fn^() -> ())@w = (move () => {
            click_counter.set(click_counter.get() + 1)
        })@w;
        let on_chk: (dyn Fn^() -> ())@w = (move () => {
            toggle_counter.set(toggle_counter.get() + 1)
        })@w;

        let btn = widget.ButtonWidget::<@w>.with_callback(1, "Apply", on_btn)@w;
        let chk = widget.CheckboxWidget::<@w>.with_callback(2, "Enabled", false, on_chk)@w;
        let txt = widget.TextInputWidget::<@w>.new(3, "", 64)@w;
        let list = widget.ListViewWidget::<@w>.new(4, 10000, 24)@w;

        // Exercise static `#UiWidget<@w>^` helper on concrete widget reference.
        let btn_pref = widget.measure_widget(btn.*^, widget.Size.new(300, 400));
        if btn_pref.width < 80 || btn_pref.height != 32 {
            return 1;
        }

        var host = widget.WidgetHost::<@w>.new();
        let _ = host.mount_widget(btn);
        let _ = host.mount_widget(chk);
        let _ = host.mount_widget(txt);
        let _ = host.mount_widget(list);

        if host.widget_count() != 4 || host.lifecycle.mounted != 4 || host.lifecycle.live() != 4 {
            return 2;
        }

        let window = layout.Rect.new(0, 0, 320, 360);
        host.layout_stack(window, layout.FlexAxis.Column, 8, layout.Align.Stretch) match {
            .ok(_) => {}
            .err(_) => { return 3; }
        };

        // Verify ListViewWidget bounded virtual window on 10,000 items.
        let (vis_first, vis_last) = list.visible_window();
        if vis_first != 0 || vis_last <= 0 || vis_last > 12 {
            return 4;
        }

        // 1. Hover & click ButtonWidget via pointer events -> activates callback & focuses btn.
        let btn_cx = btn.bounds.x + 10;
        let btn_cy = btn.bounds.y + 10;
        let _ = host.dispatch_event(input.InputEvent.PointerMove(btn_cx, btn_cy));
        if !btn.hovered {
            return 5;
        }
        let _ = host.dispatch_event(input.InputEvent.PointerDown(btn_cx, btn_cy, 0));
        if !btn.pressed || !btn.focused || !host.focus.is_focused(1) {
            return 6;
        }
        let _ = host.dispatch_event(input.InputEvent.PointerUp(btn_cx, btn_cy, 0));
        if btn.pressed || btn.clicks != 1 || click_counter.get() != 1 {
            return 7;
        }

        // Keyboard Enter on focused ButtonWidget activates it a second time.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Enter(), input.Modifiers.none()));
        if btn.clicks != 2 || click_counter.get() != 2 {
            return 8;
        }

        // 2. Tab -> CheckboxWidget -> Space toggles checked state & invokes callback.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(2) || !chk.focused || btn.focused {
            return 9;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Space(), input.Modifiers.none()));
        if !chk.checked || chk.toggles != 1 || toggle_counter.get() != 1 {
            return 10;
        }

        // Pointer click on CheckboxWidget toggles it back off.
        let _ = host.dispatch_event(input.InputEvent.PointerDown(chk.bounds.x + 8, chk.bounds.y + 8, 0));
        if chk.checked || chk.toggles != 2 || toggle_counter.get() != 2 {
            return 11;
        }

        // 3. Tab -> TextInputWidget -> type "ZIL!", Backspace -> "ZIL", ArrowLeft + '0' -> "ZI0L".
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(3) || !txt.focused {
            return 12;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(90u8), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(73u8), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(76u8), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(33u8), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Backspace(), input.Modifiers.none()));
        if !bytes_eq(txt.text_bytes(), "ZIL") || txt.cursor_pos() != 3 || txt.edits != 5 {
            return 13;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowLeft(), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(48u8), input.Modifiers.none()));
        if !bytes_eq(txt.text_bytes(), "ZI0L") || txt.cursor_pos() != 3 {
            return 14;
        }

        // 4. Tab -> ListViewWidget -> ArrowDown x3, ArrowUp x1, Wheel scroll 2400px.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(4) || !list.focused {
            return 15;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowUp(), input.Modifiers.none()));
        if list.selected_index() != 1 {
            return 16;
        }
        let _ = host.dispatch_event(input.InputEvent.Wheel(list.bounds.x + 10, list.bounds.y + 10, 2400));
        let (sf, sl) = list.visible_window();
        if list.scroll_offset() != 2400 || sf != 100 || (sl - sf) <= 0 || (sl - sf) > 12 {
            return 17;
        }

        // 5. Paint & software-rasterize deterministically.
        host.paint(window);
        if host.paint_list.len() < 12 {
            return 18;
        }
        rasterize_to_checksum(host^, 320, 360) match {
            .ok(h) => { frame_checksum_1 = h; }
            .err(_) => { return 19; }
        };
        rasterize_to_checksum(host^, 320, 360) match {
            .ok(h) => { frame_checksum_2 = h; }
            .err(_) => { return 20; }
        };

        cb_clicks = click_counter.get();
        cb_toggles = toggle_counter.get();

        // 6. Teardown: unmount_all proves mounted == unmounted and resets mounted flags.
        let d_btn: dyn widget.UiWidget<@w>@w = btn;
        let d_chk: dyn widget.UiWidget<@w>@w = chk;
        let d_txt: dyn widget.UiWidget<@w>@w = txt;
        let d_list: dyn widget.UiWidget<@w>@w = list;
        host.unmount_all();
        mounted_total = host.lifecycle.mounted;
        unmounted_total = host.lifecycle.unmounted;
        if d_btn.is_mounted() || d_chk.is_mounted() || d_txt.is_mounted() || d_list.is_mounted() {
            return 21;
        }
        if btn.mounted || chk.mounted || txt.mounted || list.mounted {
            return 25;
        }
    }

    if mounted_total != 4 || unmounted_total != 4 || mounted_total != unmounted_total {
        return 22;
    }
    if cb_clicks != 2 || cb_toggles != 2 {
        return 23;
    }
    if frame_checksum_1 == 0u64 || frame_checksum_1 != frame_checksum_2 {
        return 24;
    }
    return 0;
}

fn run_serial_scope_integration() -> i32 {
    var final_clicks: i64 = 0;
    var final_checked: bool = false;
    var final_text_ok: bool = false;
    var final_list_scroll: i64 = 0;
    var final_balanced: bool = false;
    var final_sum: u64 = 0u64;

    w: {
        let cb_hits = Cell.new(0i64)@w;
        let on_click: (dyn Fn^() -> ())@w = (move () => {
            yield_now();
            cb_hits.set(cb_hits.get() + 1)
        })@w;

        let btn = widget.ButtonWidget::<@w>.with_callback(10, "Run", on_click)@w;
        let chk = widget.CheckboxWidget::<@w>.new(20, "Auto", false)@w;
        let txt = widget.TextInputWidget::<@w>.new(30, "", 32)@w;
        let list = widget.ListViewWidget::<@w>.new(40, 500, 20)@w;
        let host = widget.WidgetHost::<@w>.new()@w;

        let _ = host.mount_widget(btn);
        let _ = host.mount_widget(chk);
        let _ = host.mount_widget(txt);
        let _ = host.mount_widget(list);

        let bounds = layout.Rect.new(0, 0, 260, 360);
        host.layout_stack(bounds, layout.FlexAxis.Column, 6, layout.Align.Stretch) match {
            .ok(_) => {}
            .err(_) => { return 50; }
        };

        // Cooperative multi-task UI interaction inside `serial @w {}` without Mutex.
        // `dispatch_scoped` takes `host: WidgetHost<@w>@w` by scope pointer (no held borrow
        // across suspension), so suspending `(dyn Fn^() -> void)@w` callbacks work seamlessly!
        serial @w {
            go {
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerDown(btn.bounds.x + 5, btn.bounds.y + 5, 0));
                yield_now();
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerUp(btn.bounds.x + 5, btn.bounds.y + 5, 0));
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.KeyDown(input.KeyCode.Space(), input.Modifiers.none()));
            };

            go {
                task.sleep_ms(6);
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerDown(chk.bounds.x + 5, chk.bounds.y + 5, 0));
                yield_now();
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.Wheel(list.bounds.x + 5, list.bounds.y + 5, 200));
            };

            go {
                task.sleep_ms(14);
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerDown(txt.bounds.x + 5, txt.bounds.y + 5, 0));
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.KeyDown(input.KeyCode.Char(79u8), input.Modifiers.none()));
                let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.KeyDown(input.KeyCode.Char(75u8), input.Modifiers.none()));
            };
        }

        host.paint(bounds);
        raster.Surface.new(260, 360) match {
            .ok(s) => {
                var surf = s;
                host.rasterize(surf~) match {
                    .ok(h) => { final_sum = h; }
                    .err(_) => { return 51; }
                }
            }
            .err(_) => { return 51; }
        };

        final_clicks = cb_hits.get();
        final_checked = chk.checked;
        final_text_ok = bytes_eq(txt.text_bytes(), "OK");
        final_list_scroll = list.scroll_offset();

        host.unmount_all();
        final_balanced = host.lifecycle.is_balanced() && host.lifecycle.mounted == 4;
    }

    if final_clicks != 2 { return 52; }
    if !final_checked { return 53; }
    if !final_text_ok { return 54; }
    if final_list_scroll != 200 { return 55; }
    if !final_balanced { return 56; }
    if final_sum == 0u64 { return 57; }
    return 0;
}

fn main() -> i32 {
    let rc1 = run_host_end_to_end();
    if rc1 != 0 {
        return rc1;
    }
    let rc2 = run_serial_scope_integration();
    if rc2 != 0 {
        return rc2;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_flex_layout_shift_tab_and_partial_unmount_dual_backend() {
    let dir = temp_dir("widget-host-flex-unmount");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_widget as widget;

fn main() -> i32 {
    var mounted_total: i64 = 0;
    var unmounted_total: i64 = 0;

    w: {
        let b1 = widget.ButtonWidget::<@w>.new(101, "One")@w;
        let b2 = widget.ButtonWidget::<@w>.new(102, "Two")@w;
        let b3 = widget.ButtonWidget::<@w>.new(103, "Three")@w;

        var host = widget.WidgetHost::<@w>.new();
        let _ = host.mount_widget(b1);
        let _ = host.mount_widget(b2);
        let _ = host.mount_widget(b3);

        var items: Vec<layout.FlexItem> = Vec.new();
        items.push(layout.FlexItem.fixed(60));
        items.push(layout.FlexItem.flexible(40, 200, 1, 40));
        items.push(layout.FlexItem.flexible(40, 200, 2, 40));
        // Row width=300, 2 gaps of 15 => available=270; fixed=60, bases=40+40 -> spare=130 -> 1:2 = 43+86 (+1 rem => 44+86) => 84, 126
        host.layout_flex_items(
            layout.Rect.new(0, 0, 300, 40),
            layout.FlexAxis.Row,
            items,
            15,
            layout.Align.Start,
            layout.Align.Stretch,
        ) match {
            .ok(_) => {}
            .err(_) => { return 1; }
        };
        if b1.bounds.width != 60 || b2.bounds.width != 84 || b3.bounds.width != 126 {
            return 2;
        }

        // Shift+Tab from unfocused focuses last widget (103), then 102, then 101.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.shift_only()));
        if !host.focus.is_focused(103) || !b3.focused {
            return 3;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.shift_only()));
        if !host.focus.is_focused(102) || !b2.focused || b3.focused {
            return 4;
        }

        // Partial unmount of currently focused widget 102 blurs focus and updates lifecycle.
        if !host.unmount_widget(102) {
            return 5;
        }
        if b2.mounted || host.widget_count() != 2 || host.lifecycle.mounted != 3 || host.lifecycle.unmounted != 1 || host.lifecycle.live() != 2 {
            return 6;
        }
        if host.focus.is_focused(102) {
            return 7;
        }

        // Unmount remaining widgets -> exact mounted == unmounted balance.
        host.unmount_all();
        mounted_total = host.lifecycle.mounted;
        unmounted_total = host.lifecycle.unmounted;
        if b1.mounted || b3.mounted || !host.lifecycle.is_balanced() {
            return 8;
        }
    }

    if mounted_total != 3 || unmounted_total != 3 {
        return 9;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_rejects_duplicate_mount_and_duplicate_id_dual_backend() {
    let dir = temp_dir("dup-mount");
    let src = r#"
import std.ui_widget as widget;

fn main() -> i32 {
    var final_balanced = false;
    var final_mounted: i64 = 0;
    var final_unmounted: i64 = 0;

    w: {
        let btn1 = widget.ButtonWidget::<@w>.new(1, "Primary")@w;
        let btn_dup_id = widget.ButtonWidget::<@w>.new(1, "DuplicateId")@w;
        let btn_premounted = widget.ButtonWidget::<@w>.new(2, "Premounted")@w;

        var host = widget.WidgetHost::<@w>.new();

        // First mount succeeds.
        if !host.mount_widget(btn1) {
            return 1;
        }
        if host.widget_count() != 1 || host.lifecycle.mounted != 1 || host.lifecycle.live() != 1 || !btn1.mounted {
            return 2;
        }

        // Mounting the exact same widget again must fail without mutating host state.
        if host.mount_widget(btn1) {
            return 3;
        }
        if host.widget_count() != 1 || host.lifecycle.mounted != 1 || host.focus.len() != 1 || host.hit_regions.len() != 1 {
            return 4;
        }

        // Mounting a different widget with the same widget_id must fail without mounting it or mutating host state.
        if host.mount_widget(btn_dup_id) {
            return 5;
        }
        if btn_dup_id.mounted || host.widget_count() != 1 || host.lifecycle.mounted != 1 || host.hit_regions.len() != 1 {
            return 6;
        }

        // Mounting a widget whose mount() returns false (already mounted externally) must fail without pushing it.
        let d_pre: dyn widget.UiWidget<@w>@w = btn_premounted;
        if !d_pre.mount() {
            return 7;
        }
        if host.mount_widget(btn_premounted) {
            return 8;
        }
        if host.widget_count() != 1 || host.lifecycle.mounted != 1 || host.focus.len() != 1 || host.hit_regions.len() != 1 {
            return 9;
        }
        let _ = d_pre.unmount();

        // Unmounting id=1 leaves host empty and lifecycle balanced.
        if !host.unmount_widget(1) {
            return 10;
        }
        if host.widget_count() != 0 || host.hit_regions.len() != 0 || host.focus.len() != 0 || btn1.mounted {
            return 11;
        }
        final_balanced = host.lifecycle.is_balanced();
        final_mounted = host.lifecycle.mounted;
        final_unmounted = host.lifecycle.unmounted;
    }

    if !final_balanced || final_mounted != 1 || final_unmounted != 1 {
        return 12;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_preserves_clip_enabled_and_routes_hover_capture_release_dual_backend() {
    let dir = temp_dir("clip-hover-capture");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_widget as widget;

fn main() -> i32 {
    var clicks_a: i64 = 0;
    var clicks_b: i64 = 0;
    var clicks_c: i64 = 0;
    var balanced = false;

    w: {
        let count_a = Cell.new(0i64)@w;
        let count_b = Cell.new(0i64)@w;
        let count_c = Cell.new(0i64)@w;

        let cb_a: (dyn Fn^() -> ())@w = (move () => { count_a.set(count_a.get() + 1) })@w;
        let cb_b: (dyn Fn^() -> ())@w = (move () => { count_b.set(count_b.get() + 1) })@w;
        let cb_c: (dyn Fn^() -> ())@w = (move () => { count_c.set(count_c.get() + 1) })@w;

        let a = widget.ButtonWidget::<@w>.with_callback(1, "A", cb_a)@w;
        let b = widget.ButtonWidget::<@w>.with_callback(2, "B", cb_b)@w;
        let c = widget.ButtonWidget::<@w>.with_callback(3, "C", cb_c)@w;
        let d = widget.ButtonWidget::<@w>.new(4, "D")@w;

        let host = widget.WidgetHost::<@w>.new()@w;
        if !host.mount_widget(a) || !host.mount_widget(b) || !host.mount_widget(c) || !host.mount_widget(d) {
            return 1;
        }

        // Position overlapping and clipped widgets:
        // A: bounds [0..100)x[0..40), custom clip [0..50)x[0..40), default z=0
        // B: bounds [120..200)x[0..40), disabled
        // C: bounds [25..55)x[0..40), overlaps A on [25..50), higher z_index=10
        // D: bounds [220..280)x[0..40) (will be unmounted to test metadata preservation)
        let clip_a = layout.Rect.new(0, 0, 50, 40);
        if !host.set_widget_bounds(1, layout.Rect.new(0, 0, 100, 40)) { return 2; }
        if !host.set_widget_clip(1, clip_a) { return 3; }
        if !host.set_widget_bounds(2, layout.Rect.new(120, 0, 80, 40)) { return 4; }
        if !host.set_widget_enabled(2, false) { return 5; }
        if !host.set_widget_bounds(3, layout.Rect.new(25, 0, 30, 40)) { return 6; }
        if !host.set_widget_z_index(3, 10) { return 7; }
        if !host.set_widget_bounds(4, layout.Rect.new(220, 0, 60, 40)) { return 8; }

        // Unmount unrelated widget D -> A's custom clip, B's enabled=false, and C's z_index=10 MUST remain intact!
        if !host.unmount_widget(4) {
            return 9;
        }
        if host.widget_count() != 3 || host.hit_regions.len() != 3 {
            return 10;
        }
        let reg_a = host.hit_regions.at(0).*;
        let reg_b = host.hit_regions.at(1).*;
        let reg_c = host.hit_regions.at(2).*;
        if reg_a.widget_id != 1 || reg_a.clip.width != 50 || reg_a.clip.height != 40 || !reg_a.enabled {
            return 11;
        }
        if reg_b.widget_id != 2 || reg_b.enabled {
            return 12;
        }
        if reg_c.widget_id != 3 || reg_c.z_order != 10 || !reg_c.enabled {
            return 13;
        }

        // PointerMove onto overlapping C/A region (35, 20): ONLY topmost C becomes hovered; occluded A stays unhovered!
        let _ = host.dispatch_event(input.InputEvent.PointerMove(35, 20));
        if !c.hovered || a.hovered || b.hovered || host.hovered_id != 3 {
            return 14;
        }

        // PointerMove onto disabled B (140, 20): C loses hover, B stays unhovered!
        let _ = host.dispatch_event(input.InputEvent.PointerMove(140, 20));
        if c.hovered || b.hovered || a.hovered || host.hovered_id != -1 {
            return 15;
        }

        // PointerDown + PointerUp on disabled B must NOT trigger B.
        let _ = host.dispatch_event(input.InputEvent.PointerDown(140, 20, 0));
        let _ = host.dispatch_event(input.InputEvent.PointerUp(140, 20, 0));
        if b.pressed || b.clicks != 0 || count_b.get() != 0 {
            return 16;
        }

        // PointerMove onto A's clipped-out region (75, 20) (inside A's bounds, outside clip [0..50)): A stays unhovered!
        let _ = host.dispatch_event(input.InputEvent.PointerMove(75, 20));
        if a.hovered || c.hovered || host.hovered_id != -1 {
            return 17;
        }

        // PointerDown inside A's visible clipped region (10, 20) captures A and sets pressed.
        let _ = host.dispatch_event(input.InputEvent.PointerDown(10, 20, 0));
        if !a.pressed || host.captured_id != 1 || c.pressed {
            return 18;
        }

        // PointerUp inside A's bounds (75, 20) but OUTSIDE A's clip rect [0..50):
        // clears pressed & capture, does NOT fire click or callback!
        let _ = host.dispatch_event(input.InputEvent.PointerUp(75, 20, 0));
        if a.pressed || host.captured_id != -1 || a.clicks != 0 || count_a.get() != 0 {
            return 19;
        }

        // PointerDown + PointerUp inside A's visible clip rect (10, 20) via dispatch_scoped:
        // fires click and increments callback count to 1!
        let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerDown(10, 20, 0));
        if !a.pressed || host.captured_id != 1 {
            return 20;
        }
        let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerUp(10, 20, 0));
        if a.pressed || host.captured_id != -1 || a.clicks != 1 || count_a.get() != 1 {
            return 21;
        }

        // Disabling a currently pressed & hovered widget C cancels press & hover without firing click!
        let _ = host.dispatch_event(input.InputEvent.PointerMove(35, 20));
        let _ = host.dispatch_event(input.InputEvent.PointerDown(35, 20, 0));
        if !c.hovered || !c.pressed || host.captured_id != 3 || host.hovered_id != 3 {
            return 22;
        }
        if !host.set_widget_enabled(3, false) {
            return 23;
        }
        if c.hovered || c.pressed || host.captured_id != -1 || host.hovered_id != -1 || c.clicks != 0 || count_c.get() != 0 {
            return 24;
        }

        clicks_a = count_a.get();
        clicks_b = count_b.get();
        clicks_c = count_c.get();

        host.unmount_all();
        balanced = host.lifecycle.is_balanced() && host.lifecycle.mounted == 4;
    }

    if clicks_a != 1 || clicks_b != 0 || clicks_c != 0 || !balanced {
        return 25;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_flex_and_scrollbar_overflow_safety_dual_backend() {
    let dir = temp_dir("flex-scrollbar-overflow");
    let src = r#"
import std.ui_layout as layout;

fn main() -> i32!layout.Error {
    // 1. Exact shrink overflow repro: 3 items with basis=2147483647, max=2147483647, min=0 in width=300.
    // Previously (item_slack * initial_excess) = 2147483647 * 6442450641 > i64::MAX!
    let huge_shrink = [
        layout.FlexItem.flexible(0, 2147483647, 0, 2147483647),
        layout.FlexItem.flexible(0, 2147483647, 0, 2147483647),
        layout.FlexItem.flexible(0, 2147483647, 0, 2147483647),
    ];
    var shrink_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()];
    layout.layout_flex(
        layout.Rect.new(0, 0, 300, 40),
        layout.FlexAxis.Row,
        huge_shrink[..]^,
        0,
        layout.Align.Start,
        layout.Align.Stretch,
        shrink_out[..]~,
    )!;
    if shrink_out[0].width != 100 || shrink_out[1].width != 100 || shrink_out[2].width != 100 {
        return 1;
    }
    if shrink_out[0].x != 0 || shrink_out[1].x != 100 || shrink_out[2].x != 200 {
        return 2;
    }

    // 2. Large grow weights: 3 items with grow=2147483647 in width=300 (spare=300).
    let huge_grow = [
        layout.FlexItem.flexible(0, 2147483647, 2147483647, 0),
        layout.FlexItem.flexible(0, 2147483647, 2147483647, 0),
        layout.FlexItem.flexible(0, 2147483647, 2147483647, 0),
    ];
    var grow_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()];
    layout.layout_flex(
        layout.Rect.new(0, 0, 300, 40),
        layout.FlexAxis.Row,
        huge_grow[..]^,
        0,
        layout.Align.Start,
        layout.Align.Stretch,
        grow_out[..]~,
    )!;
    if grow_out[0].width != 100 || grow_out[1].width != 100 || grow_out[2].width != 100 {
        return 3;
    }

    // 3. Large grow weights with huge spare (container width=2147483640, grow=2147483647 each):
    // spare * grow = 2147483640 * 2147483647 ~ 4.6e18 (safe) and 3 items -> 715827880 each.
    var huge_grow_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()];
    layout.layout_flex(
        layout.Rect.new(0, 0, 2147483640, 40),
        layout.FlexAxis.Row,
        huge_grow[..]^,
        0,
        layout.Align.Start,
        layout.Align.Stretch,
        huge_grow_out[..]~,
    )!;
    if huge_grow_out[0].width != 715827880 || huge_grow_out[1].width != 715827880 || huge_grow_out[2].width != 715827880 {
        return 4;
    }

    // 4. Scrollbar thumb with large content & scroll_y (2,000,000,000 / 1,500,000,000).
    let track = layout.Rect.new(0, 0, 12, 500);
    let thumb1 = layout.compute_scrollbar_thumb(track, 1000, 2000000000, 1500000000, 24)!;
    // travel = 500 - 24 = 476; floor(476 * 1500000000 / 1999999000) = 357
    if thumb1.height != 24 || thumb1.y != 357 || thumb1.y < track.y || thumb1.bottom() > track.bottom() {
        return 5;
    }

    // 5. Extreme i64-scale scrollbar math where travel * scroll_y would overflow i64 (~2.14e21 > i64::MAX).
    let track2 = layout.Rect.new(10, 20, 12, 500);
    let thumb2 = layout.compute_scrollbar_thumb(track2, 1000, 9000000000000000000, 4500000000000000000, 24)!;
    // travel = 476; floor(476 * 4.5e18 / (9e18 - 1000)) = 238
    if thumb2.height != 24 || thumb2.y != 258 || thumb2.y < track2.y || thumb2.bottom() > track2.bottom() {
        return 6;
    }

    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_paint_zorder_and_clip_matches_hit_test_dual_backend() {
    let dir = temp_dir("paint-zorder-clip");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_widget as widget;

struct ColorPanelButton<@w> {
    pub id: i64,
    pub bounds: layout.Rect,
    pub fill_color: raster.Color,
    pub pressed: bool,
    pub focused: bool,
    pub mounted: bool,
    pub clicks: i64,
    pub on_click: Option<(dyn Fn^() -> ())@w>,
}

impl<@w> ColorPanelButton<@w> {
    fn with_callback(
        id: i64,
        fill_color: raster.Color,
        on_click: (dyn Fn^() -> ())@w,
    ) -> ColorPanelButton<@w> {
        return ColorPanelButton {
            id: id,
            bounds: layout.Rect.empty(),
            fill_color: fill_color,
            pressed: false,
            focused: false,
            mounted: false,
            clicks: 0,
            on_click: Option.Some(on_click),
        };
    }

    fn new(id: i64, fill_color: raster.Color) -> ColorPanelButton<@w> {
        return ColorPanelButton {
            id: id,
            bounds: layout.Rect.empty(),
            fill_color: fill_color,
            pressed: false,
            focused: false,
            mounted: false,
            clicks: 0,
            on_click: Option.None(),
        };
    }
}

impl<@w> widget.UiWidget<@w> for ColorPanelButton<@w> {
    fn widget_id(self^) -> i64 with sync {
        return self.id;
    }

    fn bounds(self^) -> layout.Rect with sync {
        return self.bounds;
    }

    fn is_focusable(self^) -> bool with sync {
        return true;
    }

    fn is_mounted(self^) -> bool with sync {
        return self.mounted;
    }

    fn set_focused(self~, focused: bool) with sync {
        self.focused = focused;
    }

    fn mount(self~) -> bool with sync {
        if self.mounted {
            return false;
        }
        self.mounted = true;
        return true;
    }

    fn unmount(self~) -> bool with sync {
        if !self.mounted {
            return false;
        }
        self.mounted = false;
        self.pressed = false;
        self.focused = false;
        return true;
    }

    fn measure(self^, available: widget.Size) -> widget.Size with sync {
        return available;
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
    }

    fn paint(self^, list: raster.PaintList~, focused: bool) with sync {
        let _ = focused;
        list.fill_rect(self.bounds, self.fill_color, false);
    }

    fn handle_event(self~, event: input.InputEvent, focused: bool) -> widget.EventOutcome<@w> with sync {
        let _ = focused;
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.pressed = true;
                    return widget.EventOutcome.handled_only(true, true);
                }
                return widget.EventOutcome.ignored();
            }
            input.InputEvent.PointerUp(x, y, button) => {
                if button == 0 && self.pressed {
                    self.pressed = false;
                    if self.bounds.contains(x, y) {
                        self.clicks += 1;
                        return widget.EventOutcome.with_callback(true, true, self.on_click);
                    }
                    return widget.EventOutcome.handled_only(true, false);
                }
                return widget.EventOutcome.ignored();
            }
            _ => {
                return widget.EventOutcome.ignored();
            }
        };
    }
}

fn click_at<@w>(host: widget.WidgetHost<@w>@w, x: i64, y: i64) {
    let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerDown(x, y, 0));
    let _ = widget.WidgetHost::<@w>.dispatch_scoped(host, input.InputEvent.PointerUp(x, y, 0));
}

fn main() -> i32 {
    let red = raster.Color.rgb(220u8, 40u8, 40u8);
    let blue = raster.Color.rgb(40u8, 80u8, 220u8);
    let green = raster.Color.rgb(30u8, 200u8, 60u8);
    let bg = raster.Color.rgb(16u8, 16u8, 16u8);
    let viewport = layout.Rect.new(0, 0, 80, 40);

    var balanced = false;

    w: {
        let a_clicks = Cell.new(0i64)@w;
        let b_clicks = Cell.new(0i64)@w;

        let cb_a: (dyn Fn^() -> ())@w = (move () => { a_clicks.set(a_clicks.get() + 1) })@w;
        let cb_b: (dyn Fn^() -> ())@w = (move () => { b_clicks.set(b_clicks.get() + 1) })@w;

        // Mount A first (index 0) and B second (index 1), plus C with empty effective clip.
        let a = ColorPanelButton::<@w>.with_callback(1, red, cb_a)@w;
        let b = ColorPanelButton::<@w>.with_callback(2, blue, cb_b)@w;
        let c = ColorPanelButton::<@w>.new(3, green)@w;

        let host = widget.WidgetHost::<@w>.new()@w;
        if !host.mount_widget(a) || !host.mount_widget(b) || !host.mount_widget(c) {
            return 1;
        }

        // Overlapping full-viewport bounds:
        // A: z=100, custom clip [0..40)x[0..40)
        // B: z=0, unclipped [0..80)x[0..40)
        // C: z=500, clip disjoint from bounds -> empty effective clip, must be skipped cleanly
        if !host.set_widget_bounds(1, viewport) { return 2; }
        if !host.set_widget_z_index(1, 100) { return 3; }
        if !host.set_widget_clip(1, layout.Rect.new(0, 0, 40, 40)) { return 4; }

        if !host.set_widget_bounds(2, viewport) { return 5; }
        if !host.set_widget_z_index(2, 0) { return 6; }

        if !host.set_widget_bounds(3, viewport) { return 7; }
        if !host.set_widget_z_index(3, 500) { return 8; }
        if !host.set_widget_clip(3, layout.Rect.new(100, 0, 20, 20)) { return 9; }

        // Paint & rasterize onto 80x40 surface cleared to bg.
        host.paint(viewport);
        var surf = raster.Surface.new(80, 40) match {
            .ok(s) => s,
            .err(_) => { return 10; }
        };
        surf.clear(bg) match {
            .ok(_) => {}
            .err(_) => { return 11; }
        };
        host.rasterize(surf~) match {
            .ok(_) => {}
            .err(_) => { return 12; }
        };

        // (20, 20) is inside A's clip -> A (z=100) MUST paint red on top of B (z=0),
        // and clicking (20, 20) MUST hit A!
        let px_left = surf.pixel(20, 20) match {
            .ok(col) => col,
            .err(_) => { return 13; }
        };
        if !px_left.eq(red) {
            return 14;
        }
        click_at(host, 20, 20);
        if a_clicks.get() != 1 || b_clicks.get() != 0 || a.clicks != 1 || b.clicks != 0 {
            return 15;
        }

        // (60, 20) is outside A's clip [0..40), inside B -> MUST be B's blue (proving A was clipped),
        // and clicking (60, 20) MUST hit B!
        let px_right = surf.pixel(60, 20) match {
            .ok(col) => col,
            .err(_) => { return 16; }
        };
        if !px_right.eq(blue) {
            return 17;
        }
        click_at(host, 60, 20);
        if a_clicks.get() != 1 || b_clicks.get() != 1 || a.clicks != 1 || b.clicks != 1 {
            return 18;
        }

        // Direct hit_regions z_order mutation must be synced into widget_meta before paint:
        // raise B's hit_regions z_order to 200 -> B now paints on top at (20, 20) AND wins click!
        var reg_b = host.hit_regions.at(1).*;
        reg_b.z_order = 200;
        host.hit_regions.at_mut(1).* = reg_b;
        host.paint(viewport);
        surf.clear(bg) match {
            .ok(_) => {}
            .err(_) => { return 19; }
        };
        host.rasterize(surf~) match {
            .ok(_) => {}
            .err(_) => { return 20; }
        };
        let px_after_swap = surf.pixel(20, 20) match {
            .ok(col) => col,
            .err(_) => { return 21; }
        };
        if !px_after_swap.eq(blue) {
            return 22;
        }
        click_at(host, 20, 20);
        if a_clicks.get() != 1 || b_clicks.get() != 2 {
            return 23;
        }

        // Equal z-order tie-break: A (idx 0) and B (idx 1) both z=10, full clip ->
        // later mount index B paints last on top and wins hit_test.
        if !host.clear_widget_clip(1) { return 24; }
        if !host.set_widget_z_index(1, 10) || !host.set_widget_z_index(2, 10) { return 25; }
        host.paint(viewport);
        surf.clear(bg) match {
            .ok(_) => {}
            .err(_) => { return 26; }
        };
        host.rasterize(surf~) match {
            .ok(_) => {}
            .err(_) => { return 27; }
        };
        let px_tie = surf.pixel(20, 20) match {
            .ok(col) => col,
            .err(_) => { return 28; }
        };
        if !px_tie.eq(blue) {
            return 29;
        }
        click_at(host, 20, 20);
        if a_clicks.get() != 1 || b_clicks.get() != 3 {
            return 30;
        }

        host.unmount_all();
        balanced = host.lifecycle.is_balanced() && host.lifecycle.mounted == 3;
    }

    if !balanced {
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
fn zui_widget_host_disabled_focus_exclusion_and_negative_id_rejection_dual_backend() {
    let dir = temp_dir("disabled-focus-neg-id");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_widget as widget;

fn expect_none(opt: Option<i64>) -> bool {
    return opt match {
        Option.Some(_) => false,
        Option.None() => true,
    };
}

fn main() -> i32 {
    var balanced = false;

    // 1. FocusManager rejects negative widget IDs while accepting 0 and positive IDs.
    var fm = input.FocusManager.new();
    if fm.register(-1) || fm.register(-42) || fm.len() != 0 {
        return 1;
    }
    if !fm.register(0) || !fm.register(5) || fm.len() != 2 {
        return 2;
    }
    if fm.set_focus(-1) || !fm.set_focus(0) || !fm.is_focused(0) {
        return 3;
    }

    w: {
        let w1 = widget.ButtonWidget::<@w>.new(1, "One")@w;
        let w2 = widget.ButtonWidget::<@w>.new(2, "Two")@w;
        let w3 = widget.ButtonWidget::<@w>.new(3, "Three")@w;
        let neg1 = widget.ButtonWidget::<@w>.new(-1, "NegOne")@w;
        let neg42 = widget.ButtonWidget::<@w>.new(-42, "NegFortyTwo")@w;
        let zero = widget.ButtonWidget::<@w>.new(0, "Zero")@w;

        var host = widget.WidgetHost::<@w>.new();
        if !host.mount_widget(w1) || !host.mount_widget(w2) || !host.mount_widget(w3) {
            return 4;
        }

        // Negative widget IDs must be rejected before calling widget.mount() and without mutating host state.
        if host.mount_widget(neg1) || host.mount_widget(neg42) {
            return 5;
        }
        if neg1.mounted || neg42.mounted {
            return 6;
        }
        if host.widget_count() != 3 || host.lifecycle.mounted != 3 || host.lifecycle.unmounted != 0 || host.focus.len() != 3 || host.hit_regions.len() != 3 {
            return 7;
        }

        // Layout so PointerDown checks work against real bounds.
        host.layout_stack(layout.Rect.new(0, 0, 200, 140), layout.FlexAxis.Column, 4, layout.Align.Stretch) match {
            .ok(_) => {}
            .err(_) => { return 8; }
        };

        // Focus widget 2 via Tab x2.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(2) || !w2.focused || w1.focused || w3.focused {
            return 9;
        }

        // Disable currently focused widget 2: must blur focus, clear w2.focused, and exclude 2 from Tab/Shift+Tab!
        if !host.set_widget_enabled(2, false) {
            return 10;
        }
        if !expect_none(host.focus.focused_id()) || host.focus.is_focused(2) || w2.focused || host.focus.len() != 2 {
            return 11;
        }
        if host.focus.set_focus(2) {
            return 12;
        }

        // Clicking disabled widget 2 must NOT focus it.
        let _ = host.dispatch_event(input.InputEvent.PointerDown(w2.bounds.x + 5, w2.bounds.y + 5, 0));
        if host.focus.is_focused(2) || w2.focused {
            return 13;
        }

        // Tab forward must cycle 1 -> 3 -> 1 (skipping disabled 2).
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(1) || !w1.focused || w2.focused || w3.focused {
            return 14;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(3) || !w3.focused || w1.focused || w2.focused {
            return 15;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(1) || !w1.focused || w2.focused || w3.focused {
            return 16;
        }

        // Shift+Tab backward from 1 must cycle 1 -> 3 -> 1 (skipping disabled 2).
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.shift_only()));
        if !host.focus.is_focused(3) || !w3.focused || w1.focused || w2.focused {
            return 17;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.shift_only()));
        if !host.focus.is_focused(1) || !w1.focused || w2.focused || w3.focused {
            return 18;
        }

        // Re-enable widget 2 while widget 1 is focused:
        // 1 stays focused, and Tab visits 1 -> 2 -> 3 in original mount order!
        if !host.set_widget_enabled(2, true) {
            return 19;
        }
        if !host.focus.is_focused(1) || !w1.focused || w2.focused || host.focus.len() != 3 {
            return 20;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(2) || !w2.focused || w1.focused || w3.focused {
            return 21;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(3) || !w3.focused || w2.focused || w1.focused {
            return 22;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()));
        if !host.focus.is_focused(1) || !w1.focused || w2.focused || w3.focused {
            return 23;
        }

        // Non-negative boundary widget_id = 0 must still mount cleanly.
        if !host.mount_widget(zero) || !zero.mounted || host.widget_count() != 4 {
            return 24;
        }

        host.unmount_all();
        balanced = host.lifecycle.is_balanced() && host.lifecycle.mounted == 4;
    }

    if !balanced {
        return 25;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_list_view_bound_rows_label_pixels_and_selected_item_id_dual_backend() {
    let dir = temp_dir("listview-bound-rows");
    let src = r#"
import std.string;
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_widget as widget;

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

fn make_str(bytes: [u8]^) -> string.String {
    string.from_utf8(bytes, 128) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

fn rasterize_host<@w>(host: widget.WidgetHost<@w>^, width: i64, height: i64) -> u64!raster.Error {
    var surf = raster.Surface.new(width, height)!;
    return raster.rasterize_paint_list(surf~, host.paint_list^);
}

fn main() -> i32!raster.Error {
    var unbound_sum: u64 = 0u64;
    var bound_sum: u64 = 0u64;
    var cleared_sum: u64 = 0u64;

    w: {
        let view_rect = layout.Rect.new(0, 0, 240, 96);

        // 1. Unbound ListViewWidget renders fallback "row_0", "row_1", "row_2"
        //    and selected_item_id() falls back to selected_index().
        let unbound_list = widget.ListViewWidget::<@w>.new(10, 3, 24)@w;
        var unbound_host = widget.WidgetHost::<@w>.new();
        let _ = unbound_host.mount_widget(unbound_list);
        let _ = unbound_host.set_widget_bounds(10, view_rect);
        unbound_host.paint(view_rect);
        unbound_sum = rasterize_host(unbound_host^, 240, 96)!;
        unbound_host.unmount_all();
        if unbound_list.bound_row_count() != 0 || unbound_list.row_item_id(0) != 0 || unbound_list.selected_item_id() != -1 {
            return 1;
        }
        unbound_list.row_label(0) match {
            Option.Some(_) => { return 2; }
            Option.None() => {}
        };

        // 2. Bound ListViewWidget renders real bound labels and returns real item IDs.
        let bound_list = widget.ListViewWidget::<@w>.new(11, 0, 24)@w;
        var ids: Vec<i64> = Vec.new();
        var labels: Vec<string.String> = Vec.new();
        ids.push(42);
        labels.push(make_str("item_42 [io]"));
        ids.push(420);
        labels.push(make_str("item_420 [ui]"));
        bound_list.bind_rows(ids, labels);

        var more_ids: Vec<i64> = Vec.new();
        var more_labels: Vec<string.String> = Vec.new();
        more_ids.push(421);
        more_labels.push(make_str("item_421 [net]"));
        bound_list.append_bound_rows(more_ids, more_labels);

        if bound_list.bound_row_count() != 3 || bound_list.total_items != 3 {
            return 3;
        }
        if bound_list.row_item_id(0) != 42 || bound_list.row_item_id(1) != 420 || bound_list.row_item_id(2) != 421 || bound_list.row_item_id(3) != -1 {
            return 4;
        }
        let bytes0_ok = bound_list.row_label_bytes(0) match {
            Option.Some(b) => bytes_eq(b, "item_42 [io]"),
            Option.None() => false,
        };
        let bytes2_ok = bound_list.row_label_bytes(2) match {
            Option.Some(b) => bytes_eq(b, "item_421 [net]"),
            Option.None() => false,
        };
        if !bytes0_ok || !bytes2_ok {
            return 5;
        }
        let label0_ok = bound_list.row_label(0) match {
            Option.Some(s) => bytes_eq(string.str_as_bytes(s), "item_42 [io]"),
            Option.None() => false,
        };
        if !label0_ok {
            return 6;
        }

        var host = widget.WidgetHost::<@w>.new();
        let _ = host.mount_widget(bound_list);
        let _ = host.set_widget_bounds(11, view_rect);
        host.paint(view_rect);
        bound_sum = rasterize_host(host^, 240, 96)!;
        if bound_sum == 0u64 || bound_sum == unbound_sum {
            return 7;
        }

        // 3. Clicking row 0 selects index 0, whose real selected_item_id() is 42 (NOT 0!).
        let _ = host.dispatch_event(input.InputEvent.PointerDown(20, 12, 0));
        if bound_list.selected_index() != 0 || bound_list.selected_item_id() != 42 {
            return 8;
        }
        // ArrowDown moves to row 1 -> real selected_item_id() is 420.
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()));
        if bound_list.selected_index() != 1 || bound_list.selected_item_id() != 420 {
            return 9;
        }

        // 4. clear_bound_rows() reverts cleanly to unbound fallback rendering ("row_0", ...).
        bound_list.selected = -1;
        bound_list.focused = false;
        let _ = host.focus.blur();
        bound_list.clear_bound_rows();
        if bound_list.bound_row_count() != 0 || bound_list.row_item_id(0) != 0 {
            return 10;
        }
        host.paint(view_rect);
        cleared_sum = rasterize_host(host^, 240, 96)!;
        host.unmount_all();
        if cleared_sum != unbound_sum {
            return 11;
        }
    }

    if unbound_sum == 0u64 || bound_sum == unbound_sum || cleared_sum != unbound_sum {
        return 12;
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_retained_widget_host_zorder_cache_dirty_paint_and_utf8_text_input_dual_backend() {
    let dir = temp_dir("retained-host-utf8");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_scene as scene;
import std.ui_widget as widget;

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

fn full_repaint_checksum<@w>(
    host: widget.WidgetHost<@w>@w,
    viewport: layout.Rect,
    bg: raster.Color,
) -> u64!raster.Error {
    var surf = raster.Surface.new(viewport.width, viewport.height)!;
    surf.clear(bg)!;
    host.paint(viewport);
    return raster.rasterize_paint_list(surf~, host.paint_list^);
}

fn main() -> i32!raster.Error {
    let theme = scene.Theme.dark();
    let bg = theme.bg;
    let viewport = layout.Rect.new(0, 0, 360, 220);
    var retained = raster.Surface.new(360, 220)!;
    retained.clear(bg)!;

    w: {
        let btn = widget.ButtonWidget::<@w>.new(1, "Apply")@w;
        let chk = widget.CheckboxWidget::<@w>.new(2, "Dark", false)@w;
        let txt = widget.TextInputWidget::<@w>.new(3, "", 64)@w;
        let list = widget.ListViewWidget::<@w>.new(4, 200, 24)@w;

        let host = widget.WidgetHost::<@w>.new()@w;
        if !host.mount_widget(btn) || !host.mount_widget(chk) || !host.mount_widget(txt) || !host.mount_widget(list) {
            return 1;
        }
        let _ = host.set_widget_bounds(1, layout.Rect.new(10, 10, 90, 32));
        let _ = host.set_widget_bounds(2, layout.Rect.new(110, 10, 100, 32));
        let _ = host.set_widget_bounds(3, layout.Rect.new(220, 10, 130, 32));
        let _ = host.set_widget_bounds(4, layout.Rect.new(10, 52, 340, 158));

        // 1. ZOrderCache: paint 10 consecutive frames without Z-order changes -> exactly 1 sort!
        var frame: i64 = 0;
        while frame < 10 {
            host.paint(viewport);
            frame += 1;
        }
        if host.paint_sort_runs() != 1 {
            return 2;
        }

        // Changing Z-order via set_widget_z_index triggers exactly 1 additional sort (== 2).
        if !host.set_widget_z_index(1, 50) {
            return 3;
        }
        host.paint(viewport);
        host.paint(viewport);
        if host.paint_sort_runs() != 2 {
            return 4;
        }

        // Direct external hit_regions z_order mutation is detected and triggers 1 additional sort (== 3).
        var ext_reg = host.hit_regions.at(1).*;
        ext_reg.z_order = 80;
        host.hit_regions.at_mut(1).* = ext_reg;
        host.paint(viewport);
        if host.paint_sort_runs() != 3 {
            return 5;
        }
        // Reset back to distinct non-overlapping layout for dirty-rect equivalence test.
        let _ = host.set_widget_z_index(1, 0);
        let _ = host.set_widget_z_index(2, 1);

        // 2. Full initial paint on retained surface, then localized dirty updates via paint_dirty.
        host.paint(viewport);
        var init_sum: u64 = 0u64;
        let r_init = host.rasterize(retained~);
        r_init match {
            .ok(s) => { init_sum = s; }
            .err(_) => { return 6; }
        };
        let full_cmds = host.paint_list.len();
        if init_sum == 0u64 || host.has_dirty() {
            return 6;
        }
        // Calling paint_dirty when clean must be a no-op returning 0.
        let clean_cmds = host.paint_dirty(retained~, bg);
        if clean_cmds != 0 {
            return 7;
        }

        // Hover over ButtonWidget (10,10,90,32) -> ONLY button region dirty, strictly fewer draw cmds!
        let _ = host.dispatch_event(input.InputEvent.PointerMove(40, 24));
        if !host.has_dirty() {
            return 8;
        }
        let hover_cmds = host.paint_dirty(retained~, bg);
        if hover_cmds <= 0 || hover_cmds >= full_cmds || host.has_dirty() {
            return 9;
        }
        let ref_hover = full_repaint_checksum(host, viewport, bg)!;
        if retained.checksum() != ref_hover {
            return 10;
        }

        // Click CheckboxWidget (110,10,100,32) -> toggles checkbox + updates focus -> dirty matches full pixel-for-pixel!
        let _ = host.dispatch_event(input.InputEvent.PointerDown(130, 24, 0));
        let _ = host.dispatch_event(input.InputEvent.PointerUp(130, 24, 0));
        let chk_cmds = host.paint_dirty(retained~, bg);
        if chk_cmds <= 0 || chk_cmds >= full_cmds {
            return 11;
        }
        let ref_chk = full_repaint_checksum(host, viewport, bg)!;
        if retained.checksum() != ref_chk {
            return 12;
        }

        // Move ButtonWidget bounds -> old bounds erased + new bounds painted -> matches full pixel-for-pixel!
        let _ = host.set_widget_bounds(1, layout.Rect.new(16, 14, 80, 28));
        let move_cmds = host.paint_dirty(retained~, bg);
        if move_cmds <= 0 {
            return 13;
        }
        let ref_move = full_repaint_checksum(host, viewport, bg)!;
        if retained.checksum() != ref_move {
            return 14;
        }

        // 3. TextInputWidget multi-byte UTF-8 editing, selection, and boundary safety
        let ins1 = txt.insert_text("ab世c界");
        if !ins1 {
            return 15;
        }
        if txt.len_chars() != 5 || txt.text_len() != 5 || txt.cursor_pos() != 5 || txt.cursor_byte() != 9 || !bytes_eq(txt.text_bytes(), "ab世c界") {
            return 16;
        }
        // move_left(false) steps over 3-byte '界' cleanly (cursor_byte 9 -> 6, scalar 5 -> 4)
        let moved_left = txt.move_left(false);
        if !moved_left || txt.cursor_byte() != 6 || txt.cursor_pos() != 4 {
            return 17;
        }
        // Backspace deletes 'c' (1 byte -> "ab世界"), second backspace deletes '世' (3 bytes -> "ab界")
        let bs1 = txt.backspace();
        if !bs1 || !bytes_eq(txt.text_bytes(), "ab世界") || txt.cursor_byte() != 5 {
            return 18;
        }
        let bs2 = txt.backspace();
        if !bs2 || !bytes_eq(txt.text_bytes(), "ab界") || txt.cursor_byte() != 2 || txt.len_chars() != 3 {
            return 19;
        }
        // delete_forward deletes 3-byte '界' cleanly -> "ab"
        let del1 = txt.delete_forward();
        if !del1 || !bytes_eq(txt.text_bytes(), "ab") || txt.len_chars() != 2 {
            return 20;
        }
        // select_all + insert_text replaces cleanly
        txt.select_all();
        if !txt.has_selection() {
            return 21;
        }
        let ins2 = txt.insert_text("ZIL");
        if !ins2 {
            return 21;
        }
        if txt.has_selection() || !bytes_eq(txt.text_bytes(), "ZIL") || txt.len_chars() != 3 {
            return 22;
        }
        // Shift+ArrowLeft selection via host event dispatch + typing replaces selected char
        let _ = host.dispatch_event(input.InputEvent.PointerDown(240, 24, 0));
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.ArrowLeft(), input.Modifiers.shift_only()));
        if !txt.has_selection() {
            return 23;
        }
        let _ = host.dispatch_event(input.InputEvent.KeyDown(input.KeyCode.Char(85u8), input.Modifiers.none()));
        if !bytes_eq(txt.text_bytes(), "ZIU") || txt.has_selection() {
            return 24;
        }

        // Paint dirty after UTF-8 text edits -> still matches full repaint pixel-for-pixel!
        let _ = host.paint_dirty(retained~, bg);
        let ref_txt = full_repaint_checksum(host, viewport, bg)!;
        if retained.checksum() != ref_txt {
            return 25;
        }

        host.unmount_all()
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_unmount_stable_zorder_external_z_swap_and_unmount_all_dirty_dual_backend() {
    let dir = temp_dir("unmount-zorder-dirty");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_widget as widget;

struct ColorBox<@w> {
    pub id: i64,
    pub bounds: layout.Rect,
    pub color: raster.Color,
    pub mounted: bool,
    pub clicks: i64,
}

impl<@w> widget.UiWidget<@w> for ColorBox<@w> {
    fn widget_id(self^) -> i64 with sync { return self.id; }
    fn bounds(self^) -> layout.Rect with sync { return self.bounds; }
    fn is_focusable(self^) -> bool with sync { return false; }
    fn is_mounted(self^) -> bool with sync { return self.mounted; }
    fn set_focused(self~, _focused: bool) with sync {}
    fn mount(self~) -> bool with sync {
        if self.mounted { return false; }
        self.mounted = true;
        return true;
    }
    fn unmount(self~) -> bool with sync {
        if !self.mounted { return false; }
        self.mounted = false;
        return true;
    }
    fn measure(self^, _available: widget.Size) -> widget.Size with sync {
        return widget.Size.new(self.bounds.width, self.bounds.height);
    }
    fn layout(self~, bounds: layout.Rect) with sync { self.bounds = bounds; }
    fn paint(self^, list: raster.PaintList~, _focused: bool) with sync {
        list.fill_rect(self.bounds, self.color, false);
    }
    fn handle_event(self~, event: input.InputEvent, _focused: bool) -> widget.EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.clicks += 1;
                    return widget.EventOutcome.handled_only(false, false);
                }
                return widget.EventOutcome.ignored();
            }
            _ => { return widget.EventOutcome.ignored(); }
        };
    }
}

fn full_checksum<@w>(host: widget.WidgetHost<@w>@w, vp: layout.Rect, bg: raster.Color) -> u64!raster.Error {
    var surf = raster.Surface.new(vp.width, vp.height)!;
    surf.clear(bg)!;
    host.paint(vp);
    return raster.rasterize_paint_list(surf~, host.paint_list^);
}

fn main() -> i32!raster.Error {
    let vp = layout.Rect.new(0, 0, 120, 60);
    let bg = raster.Color.rgb(18u8, 20u8, 26u8);
    let green = raster.Color.rgb(40u8, 190u8, 80u8);
    let blue = raster.Color.rgb(40u8, 110u8, 240u8);
    let red = raster.Color.rgb(220u8, 50u8, 60u8);

    var surf = raster.Surface.new(120, 60)!;
    surf.clear(bg)!;
    var empty_ref = raster.Surface.new(120, 60)!;
    empty_ref.clear(bg)!;

    w: {
        // 1. Exact 3-widget counterexample:
        //    A (left, default Z=0), B (right, default Z=1, blue), C (right overlapping, custom Z=0, red).
        let box_a = ColorBox::<@w> { id: 1, bounds: layout.Rect.new(10, 10, 30, 30), color: green, mounted: false, clicks: 0 }@w;
        let box_b = ColorBox::<@w> { id: 2, bounds: layout.Rect.new(60, 10, 40, 40), color: blue, mounted: false, clicks: 0 }@w;
        let box_c = ColorBox::<@w> { id: 3, bounds: layout.Rect.new(60, 10, 40, 40), color: red, mounted: false, clicks: 0 }@w;
        let host = widget.WidgetHost::<@w>.new()@w;

        if !host.mount_widget(box_a) || !host.mount_widget(box_b) || !host.mount_widget(box_c) {
            return 1;
        }
        if !host.set_widget_z_index(3, 0) {
            return 2;
        }

        // Initial full paint: B (Z=1) is visually & hit-test on top of C (Z=0).
        host.paint(vp);
        let r0 = host.rasterize(surf~);
        r0 match {
            .ok(_) => {}
            .err(_) => { return 3; }
        };
        if !surf.pixel(20, 20)!.eq(green) || !surf.pixel(75, 25)!.eq(blue) {
            return 4;
        }
        let _ = host.dispatch_event(input.InputEvent.PointerDown(75, 25, 0));
        if box_b.clicks != 1 || box_c.clicks != 0 {
            return 5;
        }

        // Unmount A (left): B's default Z MUST remain 1 (NOT shift to 0!).
        // paint_dirty erases A on the left, keeps B blue on the right, matches full repaint,
        // and clicking right STILL hits B!
        if !host.unmount_widget(1) {
            return 6;
        }
        let cmds_after_unmount = host.paint_dirty(surf~, bg);
        if cmds_after_unmount <= 0 {
            return 7;
        }
        if !surf.pixel(20, 20)!.eq(bg) || !surf.pixel(75, 25)!.eq(blue) {
            return 8;
        }
        let ref_after_unmount = full_checksum(host, vp, bg)!;
        if surf.checksum() != ref_after_unmount {
            return 9;
        }
        let _ = host.dispatch_event(input.InputEvent.PointerDown(75, 25, 0));
        if box_b.clicks != 2 || box_c.clicks != 0 {
            return 10;
        }

        // 2. External hit_regions Z-order mutation (swap C above B):
        //    paint_dirty MUST detect the external Z change, dirty C's overlapped region,
        //    repaint C (red) on top of B, and agree with hit_test!
        var reg_c = host.hit_regions.at(1).*;
        if reg_c.widget_id != 3 {
            return 11;
        }
        reg_c.z_order = 50;
        host.hit_regions.at_mut(1).* = reg_c;
        let cmds_after_swap = host.paint_dirty(surf~, bg);
        if cmds_after_swap <= 0 {
            return 12;
        }
        if !surf.pixel(75, 25)!.eq(red) {
            return 13;
        }
        let ref_after_swap = full_checksum(host, vp, bg)!;
        if surf.checksum() != ref_after_swap {
            return 14;
        }
        let _ = host.dispatch_event(input.InputEvent.PointerDown(75, 25, 0));
        if box_b.clicks != 2 || box_c.clicks != 1 {
            return 15;
        }

        // 3. unmount_all() MUST preserve dirty regions for all previously mounted widgets
        //    so paint_dirty erases every stale pixel back to bg!
        host.unmount_all();
        if !host.has_dirty() {
            return 16;
        }
        let cmds_after_clear = host.paint_dirty(surf~, bg);
        if cmds_after_clear <= 0 {
            return 17;
        }
        if surf.checksum() != empty_ref.checksum() {
            return 18;
        }
        if host.has_dirty() || host.paint_dirty(surf~, bg) != 0 {
            return 19;
        }
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn zui_widget_host_direct_index_paint_order_many_widgets_dual_backend() {
    let dir = temp_dir("direct-index-220");
    let src = r#"
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_widget as widget;

struct TileWidget<@w> {
    pub id: i64,
    pub bounds: layout.Rect,
    pub active: bool,
    pub mounted: bool,
}

impl<@w> widget.UiWidget<@w> for TileWidget<@w> {
    fn widget_id(self^) -> i64 with sync { return self.id; }
    fn bounds(self^) -> layout.Rect with sync { return self.bounds; }
    fn is_focusable(self^) -> bool with sync { return false; }
    fn is_mounted(self^) -> bool with sync { return self.mounted; }
    fn set_focused(self~, _focused: bool) with sync {}
    fn mount(self~) -> bool with sync {
        if self.mounted { return false; }
        self.mounted = true;
        return true;
    }
    fn unmount(self~) -> bool with sync {
        if !self.mounted { return false; }
        self.mounted = false;
        return true;
    }
    fn measure(self^, _available: widget.Size) -> widget.Size with sync {
        return widget.Size.new(self.bounds.width, self.bounds.height);
    }
    fn layout(self~, bounds: layout.Rect) with sync { self.bounds = bounds; }
    fn paint(self^, list: raster.PaintList~, _focused: bool) with sync {
        let c = if self.active {
            raster.Color.rgb(240u8, 190u8, 40u8)
        } else {
            raster.Color.rgb(u8(40 + (self.id % 160)), u8(60 + (self.id % 120)), 140u8)
        };
        list.fill_rect(self.bounds, c, false);
    }
    fn handle_event(self~, event: input.InputEvent, _focused: bool) -> widget.EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.active = !self.active;
                    return widget.EventOutcome.handled_only(true, false);
                }
                return widget.EventOutcome.ignored();
            }
            _ => { return widget.EventOutcome.ignored(); }
        };
    }
}

fn full_checksum<@w>(host: widget.WidgetHost<@w>@w, vp: layout.Rect, bg: raster.Color) -> u64!raster.Error {
    var surf = raster.Surface.new(vp.width, vp.height)!;
    surf.clear(bg)!;
    host.paint(vp);
    return raster.rasterize_paint_list(surf~, host.paint_list^);
}

fn main() -> i32!raster.Error {
    let vp = layout.Rect.new(0, 0, 240, 240);
    let bg = raster.Color.rgb(16u8, 18u8, 22u8);
    var surf = raster.Surface.new(240, 240)!;
    surf.clear(bg)!;

    w: {
        let host = widget.WidgetHost::<@w>.new()@w;
        // Mount 220 tiled widgets (20 cols x 11 rows) with varied custom Z-orders.
        var i: i64 = 0;
        while i < 220 {
            let col = i % 20;
            let row = i / 20;
            let tile = TileWidget::<@w> {
                id: i + 1,
                bounds: layout.Rect.new(col * 12, row * 20, 10, 18),
                active: false,
                mounted: false,
            }@w;
            if !host.mount_widget(tile) {
                return 1;
            }
            // Assign non-monotonic Z-order so sorting is genuinely exercised.
            if !host.set_widget_z_index(i + 1, i32((220 - i) % 17)) {
                return 2;
            }
            i += 1;
        }
        if host.widget_count() != 220 {
            return 3;
        }

        // Initial full paint triggers exactly 1 sort across all 220 widgets.
        host.paint(vp);
        let r_init = host.rasterize(surf~);
        r_init match {
            .ok(_) => {}
            .err(_) => { return 4; }
        };
        if host.paint_sort_runs() != 1 {
            return 5;
        }

        // Click 10 individual tiles across the 220-widget grid -> each paint_dirty
        // runs in O(N) direct-index order, performs ZERO additional sorts (paint_sort_runs == 1),
        // executes only 2 draw cmds (dirty bg fill + 1 tile), and matches full paint pixel-for-pixel!
        var step: i64 = 0;
        while step < 10 {
            let target_idx = step * 21;
            let col = target_idx % 20;
            let row = target_idx / 20;
            let px = col * 12 + 4;
            let py = row * 20 + 8;
            if !host.dispatch_event(input.InputEvent.PointerDown(px, py, 0)) {
                return 6;
            }
            let executed = host.paint_dirty(surf~, bg);
            if executed <= 0 || executed > 4 {
                return 7;
            }
            if host.paint_sort_runs() != 1 {
                return 8;
            }
            step += 1;
        }

        let ref_sum = full_checksum(host, vp, bg)!;
        if surf.checksum() != ref_sum {
            return 9;
        }
        if host.paint_sort_runs() != 1 {
            return 10;
        }

        host.unmount_all();
        if !host.lifecycle.is_balanced() || host.lifecycle.mounted != 220 {
            return 11;
        }
    }
    return 0;
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    assert_eq!(build_and_run_dual(&dir, &entry), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
