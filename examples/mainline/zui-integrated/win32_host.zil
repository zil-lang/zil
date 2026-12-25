// Windows GDI DIB host for the ZUI integrated application (`app.zil`).
//
// Concurrency & Rendering Architecture:
// - The main Win32 OS thread owns `HWND` and pumps `GetMessageW` STRICTLY OUTSIDE
//   `serial @w {}` so OS message waiting NEVER holds the `serial @w` execution token.
// - A structured `ui_task` owns window scope `w:` and runs `serial @w {}`, driving
//   `app.IntegratedApp<@w>`, standard `std.ui_widget` widgets (`TextInputWidget`,
//   `CheckboxWidget`, `ButtonWidget`, `ListViewWidget` with bound row data, overlaid
//   clipped `StatusBadgeWidget`), `(dyn Fn^)@w` callbacks, software `Surface`
//   rasterization, and concurrent `go@search_loop` chunked search tasks.
// - Every frame rasterized into `std.ui_raster.Surface` is published as an immutable
//   32-bit top-down BGRA DIB packet via coalesced non-blocking `snap_chan` and blitted
//   directly to the real Win32 window HDC via `gdi32.dll` `StretchDIBits` in `WM_PAINT`.
// - All Win32 client-area pointer events (`WM_MOUSEMOVE`, `WM_LBUTTONDOWN`,
//   `WM_LBUTTONUP`) carry raw client coordinates and current client dimensions
//   `(client_x, client_y, client_w, client_h)` into `serial @w {}` and are mapped
//   inside the UI task via `app.client_to_logical` against `ctrl.surface`'s own
//   authoritative dimensions (FIFO-ordered after queued `Resize`), matching
//   `StretchDIBits` scaling without racing against stale frame snapshots.
// - Measures Tier-3 Win32 **coalesced input-to-EndPaint latency**
//   (`coalesced_input_to_endpaint_us`: first pending input timestamp to `EndPaint`
//   completion, distinct from Tier-1 headless logical render and Tier-2 headless
//   `600x360` software RGBA rasterization). Latency sample recording is strictly gated
//   behind `ZIL_ZUI_WIN32_SMOKE=1` so interactive windows never grow memory unboundedly.

import std.env;
import std.io;
import std.string;
import std.task;
import std.time;
import std.ui_input as input;
import std.ui_widget as widget;
import app;

struct WinRect { left: i32, top: i32, right: i32, bottom: i32, }
struct WinPoint { x: i32, y: i32, }
struct WinMessage {
    window: c_handle, message: i32, wparam: i64, lparam: i64,
    time: i32, point: WinPoint, private_data: i32,
}
struct WinPaint {
    dc: c_handle, erase: i32, area: WinRect, restore: i32, update: i32,
    reserved: [u8; 32],
}
struct WinWindowClass {
    size: i32, style: i32,
    procedure: extern "C" fn(c_handle, i32, i64, i64) -> i64,
    class_extra: i32, window_extra: i32, instance: c_handle,
    icon: c_handle, cursor: c_handle, background: c_handle,
    menu_name: c_handle, class_name: u8^&, small_icon: c_handle,
}
struct WinBitmapInfo {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
    bmi_colors: u32,
}

extern "C" fn GetModuleHandleW(name: c_handle) -> c_handle;
extern "C" fn RegisterClassExW(value: WinWindowClass^&) -> u16;
extern "C" fn UnregisterClassW(name: u8^&, instance: c_handle) -> i32;
extern "C" fn CreateWindowExW(
    ex_style: i32, class_name: u8^&, title: u8^&,
    style: i32, x: i32, y: i32, width: i32, height: i32,
    parent: c_handle, menu: c_handle, instance: c_handle, parameter: c_handle,
) -> c_handle;
extern "C" fn DefWindowProcW(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i64;
extern "C" fn GetMessageW(message: WinMessage~&, window: c_handle, first: i32, last: i32) -> i32;
extern "C" fn TranslateMessage(message: WinMessage^&) -> i32;
extern "C" fn DispatchMessageW(message: WinMessage^&) -> i64;
extern "C" fn ShowWindow(window: c_handle, show: i32) -> i32;
extern "C" fn DestroyWindow(window: c_handle) -> i32;
extern "C" fn PostQuitMessage(code: i32);
extern "C" fn PostMessageW(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i32;
extern "C" fn SetWindowTextW(window: c_handle, text: u8^&) -> i32;
extern "C" fn GetClientRect(window: c_handle, rect: WinRect~&) -> i32;
extern "C" fn InvalidateRect(window: c_handle, rect: c_handle, erase: i32) -> i32;
extern "C" fn SetTimer(window: c_handle, id: usize, elapse_ms: u32, timer_func: c_handle) -> usize;
extern "C" fn KillTimer(window: c_handle, id: usize) -> i32;
extern "C" fn BeginPaint(window: c_handle, paint: WinPaint~&) -> c_handle;
extern "C" fn EndPaint(window: c_handle, paint: WinPaint^&) -> i32;
extern "C" fn GetCursor() -> c_handle;
extern "C" fn StretchDIBits(
    dc: c_handle,
    x_dest: i32,
    y_dest: i32,
    dest_width: i32,
    dest_height: i32,
    x_src: i32,
    y_src: i32,
    src_width: i32,
    src_height: i32,
    bits: u8^&,
    bmi: WinBitmapInfo^&,
    usage: u32,
    rop: u32,
) -> i32;

fn encode_utf16_ascii(text: [u8]^) -> Vec<u8> {
    var out: Vec<u8> = Vec.new();
    let _ = out.reserve((text.len() + 1) * 2);
    var i: i64 = 0;
    while i < text.len() {
        out.push(text[i]);
        out.push(0u8);
        i += 1;
    }
    out.push(0u8);
    out.push(0u8);
    return out;
}

fn set_window_title(window: c_handle, title: string.String^) {
    let wide = encode_utf16_ascii(string.as_bytes(title));
    let view = wide.as_slice();
    unsafe {
        let _ = SetWindowTextW(window, view[0]^);
    }
}

fn is_smoke_mode() -> bool {
    env.get("ZIL_ZUI_WIN32_SMOKE") match {
        Option.None() => { return false; }
        Option.Some(val) => {
            let view = val.as_slice();
            return view.len() == 1 && view[0] == 49u8;
        }
    };
}

fn pack_lparam(x: i64, y: i64) -> i64 {
    return ((y & 65535) << 16) | (x & 65535);
}

fn unpack_signed_i16(raw: i64) -> i64 {
    let v = raw & 65535;
    return if v >= 32768 { v - 65536 } else { v };
}

fn query_client_size(window: c_handle, fallback_w: i64, fallback_h: i64) -> (i64, i64) {
    var client = WinRect { left: 0, top: 0, right: i32(fallback_w), bottom: i32(fallback_h) };
    unsafe {
        let _ = GetClientRect(window, client~);
    }
    let cw = if client.right > client.left { i64(client.right - client.left) } else { fallback_w };
    let ch = if client.bottom > client.top { i64(client.bottom - client.top) } else { fallback_h };
    return (cw, ch);
}

struct RegisteredClass { instance: c_handle, class_utf16: Vec<u8>, }
impl Drop for RegisteredClass {
    fn drop(self~) {
        let view = self.class_utf16.as_slice();
        if view.len() >= 2 {
            unsafe { let _ = UnregisterClassW(view[0]^, self.instance); }
        }
    }
}

struct OwnedWindow { raw: c_handle, }
impl Drop for OwnedWindow {
    fn drop(self~) { unsafe { let _ = DestroyWindow(self.raw); } }
}

enum UiCommand {
    Input(input.InputEvent, u64),
    ClientPointer(app.ClientPointerEvent, u64),
    WheelScroll(i64, u64),
    Resize(i64, i64, u64),
    CloseWindow,
}

struct Win32FramePacket {
    pub width: i64,
    pub height: i64,
    pub bgra_pixels: Vec<u8>,
    pub checksum: u64,
    pub title_text: string.String,
    pub query: string.String,
    pub only_io: bool,
    pub searching: bool,
    pub query_gen: u64,
    pub match_count: i64,
    pub selected_item_id: i64,
    pub row0_item_id: i64,
    pub row0_label: string.String,
    pub list_scroll_y: i64,
    pub zorder_clip_ok: bool,
    pub search_cx: i64,
    pub search_cy: i64,
    pub clear_cx: i64,
    pub clear_cy: i64,
    pub row0_cx: i64,
    pub row0_cy: i64,
    pub toggle_callbacks: i64,
    pub clear_callbacks: i64,
    pub interleaved_inputs: i64,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
    pub in_flight_batch: bool,
    pub input_ts_ns: u64,
}

struct Win32RunSummary {
    pub mounted: i64,
    pub unmounted: i64,
    pub lifecycle_balanced: bool,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
    pub interleaved_inputs: i64,
    pub stale_applied: i64,
    pub zorder_clip_ok: bool,
}

struct Win32Bridge {
    pub snap_chan: task.Chan<Win32FramePacket>,
    pub window_raw: c_handle,
}

fn publish_win32_frame<@a, @w>(
    ctrl: app.IntegratedApp<@w>@w,
    bridge: Win32Bridge@a,
    in_flight_batch: bool,
    input_ts_ns: u64,
) {
    let q = ctrl.clone_query();
    let title = app.format_title_text(
        q^,
        ctrl.only_io(),
        ctrl.searching,
        ctrl.match_count(),
        ctrl.selected_item_id,
    );
    let (scx, scy) = ctrl.search_input_center();
    let (ccx, ccy) = ctrl.clear_button_center();
    let (r0x, r0y) = ctrl.list_row_center(0);
    let packet = Win32FramePacket {
        width: ctrl.width,
        height: ctrl.height,
        bgra_pixels: app.export_bgra_pixels(ctrl),
        checksum: app.surface_checksum(ctrl),
        title_text: title,
        query: q,
        only_io: ctrl.only_io(),
        searching: ctrl.searching,
        query_gen: ctrl.query_gen,
        match_count: ctrl.match_count(),
        selected_item_id: ctrl.selected_item_id,
        row0_item_id: ctrl.list_view.row_item_id(0),
        row0_label: ctrl.clone_row_label(0),
        list_scroll_y: ctrl.list_view.scroll_offset(),
        zorder_clip_ok: ctrl.zorder_clip_ok,
        search_cx: scx,
        search_cy: scy,
        clear_cx: ccx,
        clear_cy: ccy,
        row0_cx: r0x,
        row0_cy: r0y,
        toggle_callbacks: ctrl.actions.toggle_callbacks,
        clear_callbacks: ctrl.actions.clear_callbacks,
        interleaved_inputs: ctrl.interleaved_inputs_during_search,
        tasks_started: ctrl.metrics.tasks_started,
        tasks_finished: ctrl.metrics.tasks_finished,
        tasks_cancelled: ctrl.metrics.tasks_cancelled,
        in_flight_batch: in_flight_batch,
        input_ts_ns: input_ts_ns,
    };
    let rem = bridge.snap_chan.try_send(packet);
    rem match {
        Option.None() => {}
        Option.Some(returned) => {
            let _ = bridge.snap_chan.try_recv();
            let _ = bridge.snap_chan.try_send(returned);
        }
    };
    unsafe {
        let _ = PostMessageW(bridge.window_raw, 32771, 0, 0);
    }
}

fn paint_dib_frame(window: c_handle, frame: Win32FramePacket^) -> bool {
    var paint = WinPaint {
        dc: c_null(), erase: 0,
        area: WinRect { left: 0, top: 0, right: 0, bottom: 0 },
        restore: 0, update: 0,
        reserved: [0u8,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
    };
    var blitted = false;
    unsafe {
        let dc = BeginPaint(window, paint~);
        if dc == c_null() {
            PostQuitMessage(21);
            return false;
        }
        var client = WinRect { left: 0, top: 0, right: i32(frame.width), bottom: i32(frame.height) };
        let _ = GetClientRect(window, client~);
        let dest_w = if client.right > client.left { client.right - client.left } else { i32(frame.width) };
        let dest_h = if client.bottom > client.top { client.bottom - client.top } else { i32(frame.height) };
        let pixels = frame.bgra_pixels.as_slice();
        if frame.width > 0 && frame.height > 0 && pixels.len() >= frame.width * frame.height * 4 {
            let bmi = WinBitmapInfo {
                bi_size: 40u32,
                bi_width: i32(frame.width),
                bi_height: 0 - i32(frame.height),
                bi_planes: 1u16,
                bi_bit_count: 32u16,
                bi_compression: 0u32,
                bi_size_image: u32(pixels.len()),
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0u32,
                bi_clr_important: 0u32,
                bmi_colors: 0u32,
            };
            let lines = StretchDIBits(
                dc,
                0,
                0,
                dest_w,
                dest_h,
                0,
                0,
                i32(frame.width),
                i32(frame.height),
                pixels[0]^,
                bmi^,
                0u32,
                0x00CC0020u32,
            );
            if lines > 0 {
                blitted = true;
            }
        }
        let _ = EndPaint(window, paint^);
    }
    return blitted;
}

fn integrated_wnd_proc(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i64 {
    unsafe {
        if message == 5 {
            let new_w = lparam & 65535;
            let new_h = (lparam >> 16) & 65535;
            let _ = PostMessageW(window, 32769, new_w, new_h);
            return 0;
        }
        if message == 20 {
            return 1;
        }
        if message == 16 {
            let _ = PostMessageW(window, 32770, 0, 0);
            return 0;
        }
        if message == 2 {
            return 0;
        }
        return DefWindowProcW(window, message, wparam, lparam);
    }
}

fn main() -> i32 {
    let smoke_mode = is_smoke_mode();

    var exit_code: i32 = 0;
    var summary = Win32RunSummary {
        mounted: 0,
        unmounted: 0,
        lifecycle_balanced: false,
        tasks_started: 0,
        tasks_finished: 0,
        tasks_cancelled: 0,
        interleaved_inputs: 0,
        stale_applied: 0,
        zorder_clip_ok: false,
    };
    var painted_frames: i64 = 0;
    var pre_close_cancelled: i64 = 0;
    var final_search_gen: u64 = 0u64;
    var saw_final_gen_batch_in_flight = false;
    var close_posted = false;
    var smoke_selected_item_id: i64 = -1;
    var smoke_resize_race_ok = false;
    var saw_stale_frame_during_race_click = false;
    var race_clear_before: i64 = 0;
    var race_toggle_before: i64 = 0;
    var win32_coalesced_input_to_endpaint = if smoke_mode {
        app.LatencyHistogram.new()
    } else {
        app.LatencyHistogram.disabled()
    };

    let ui_chan = task.Chan::<UiCommand>.new(64i64);

    app_scope: {
        let class_name = encode_utf16_ascii("ZIL.ZUI.Integrated.Host");
        let init_title = encode_utf16_ascii("ZIL ZUI Integrated - All (10000 matches)");

        var raw_instance = c_null();
        var raw_window = c_null();
        var class_ok = false;
        unsafe {
            raw_instance = GetModuleHandleW(c_null());
            if raw_instance != c_null() {
                let class_view = class_name.as_slice();
                let title_view = init_title.as_slice();
                let class = WinWindowClass {
                    size: 80,
                    style: 3,
                    procedure: c_callback(integrated_wnd_proc),
                    class_extra: 0,
                    window_extra: 0,
                    instance: raw_instance,
                    icon: c_null(),
                    cursor: GetCursor(),
                    background: c_null(),
                    menu_name: c_null(),
                    class_name: class_view[0]^,
                    small_icon: c_null(),
                };
                let atom = RegisterClassExW(class^);
                if atom != 0u16 {
                    class_ok = true;
                    raw_window = CreateWindowExW(
                        0,
                        class_view[0]^,
                        title_view[0]^,
                        0x00CF0000,
                        100,
                        80,
                        640,
                        420,
                        c_null(),
                        c_null(),
                        raw_instance,
                        c_null(),
                    );
                }
            }
        }

        if raw_instance == c_null() { return 10; }
        if !class_ok { return 11; }
        let registered = RegisteredClass { instance: raw_instance, class_utf16: class_name };
        if raw_window == c_null() {
            let _ = registered;
            return 12;
        }
        let window = OwnedWindow { raw: raw_window };
        let catalog = app.Catalog {
            items: app.build_catalog(app.dataset_size()),
        }@app_scope;
        let bridge = Win32Bridge {
            snap_chan: task.Chan::<Win32FramePacket>.new(64i64),
            window_raw: window.raw,
        }@app_scope;

        let (init_w, init_h) = query_client_size(window.raw, app.default_width(), app.default_height());

        ui_host: {
            let ui_task = go@ui_host {
                var out = Win32RunSummary {
                    mounted: 0,
                    unmounted: 0,
                    lifecycle_balanced: false,
                    tasks_started: 0,
                    tasks_finished: 0,
                    tasks_cancelled: 0,
                    interleaved_inputs: 0,
                    stale_applied: 0,
                    zorder_clip_ok: false,
                };
                w: {
                    let actions = app.ActionBridge.new()@w;
                    let metrics = app.SearchMetrics.new()@w;

                    let on_toggle_io: (dyn Fn^() -> ())@w = (move () => {
                        actions.filter_toggled = true;
                        actions.toggle_callbacks += 1;
                    })@w;
                    let on_clear: (dyn Fn^() -> ())@w = (move () => {
                        actions.clear_requested = true;
                        actions.clear_callbacks += 1;
                    })@w;
                    let on_badge_click: (dyn Fn^() -> ())@w = (move () => {
                        actions.badge_callbacks += 1;
                    })@w;

                    let search_input = widget.TextInputWidget::<@w>.new(app.id_search_input(), "", 64)@w;
                    let io_filter = widget.CheckboxWidget::<@w>.with_callback(
                        app.id_io_filter(),
                        "Only [io]",
                        false,
                        on_toggle_io,
                    )@w;
                    let clear_button = widget.ButtonWidget::<@w>.with_callback(
                        app.id_clear_button(),
                        "Clear",
                        on_clear,
                    )@w;
                    let list_view = widget.ListViewWidget::<@w>.new(app.id_list_view(), app.dataset_size(), 24)@w;
                    let status_badge = app.StatusBadgeWidget::<@w>.with_callback(
                        app.id_status_badge(),
                        "10000 items",
                        on_badge_click,
                    )@w;
                    let host = widget.WidgetHost::<@w>.new()@w;

                    let ctrl = app.IntegratedApp::<@w>.new(
                        catalog.items^,
                        host,
                        search_input,
                        io_filter,
                        clear_button,
                        list_view,
                        status_badge,
                        actions,
                        metrics,
                        init_w,
                        init_h,
                    )@w;

                    ctrl.latency.set_enabled(false);
                    let _ = host.mount_widget(search_input);
                    let _ = host.mount_widget(io_filter);
                    let _ = host.mount_widget(clear_button);
                    let _ = host.mount_widget(list_view);
                    let _ = host.mount_widget(status_badge);
                    app.init_layout(ctrl, catalog.items^);
                    let _ = app.paint_and_rasterize(ctrl);
                    publish_win32_frame(ctrl, bridge, false, 0u64);

                    let is_gen_active: (dyn Fn^(u64) -> bool)@w = (move (gen: u64) -> bool => {
                        return ctrl.is_gen_active(gen);
                    })@w;
                    let on_chunk: (dyn Fn^(u64, app.SearchChunk, bool) -> bool)@w = (move (gen: u64, chunk: app.SearchChunk, done: bool) -> bool => {
                        let applied = app.apply_search_chunk(ctrl, gen, chunk, done);
                        if applied {
                            publish_win32_frame(ctrl, bridge, !done, 0u64);
                        }
                        return applied;
                    })@w;

                    serial @w {
                        search_loop: {
                            var active_search: Option<Task<@search_loop, bool>> = Option.None();
                            loop {
                                ui_chan.recv() match {
                                    Option.None() => { break; }
                                    Option.Some(cmd) => {
                                        cmd match {
                                            UiCommand.Input(ev, ts_ns) => {
                                                var delay_ms: u64 = 0u64;
                                                if smoke_mode && (ctrl.query_gen == 0u64 || ctrl.query_gen >= 4u64) {
                                                    delay_ms = 35u64;
                                                }
                                                let step = app.dispatch_and_paint(ctrl, ev, delay_ms);
                                                if step.start_search {
                                                    app.cancel_active_search(active_search~);
                                                    let req = app.SearchRequest {
                                                        gen: step.search_gen,
                                                        query: ctrl.clone_query(),
                                                        only_io: ctrl.only_io(),
                                                        delay_ms: step.search_delay_ms,
                                                    };
                                                    let t = go@search_loop {
                                                        return app.run_chunked_search(req, catalog, is_gen_active, on_chunk, metrics, 500);
                                                    };
                                                    active_search = Option.Some(t);
                                                }
                                                publish_win32_frame(ctrl, bridge, false, ts_ns)
                                            }
                                            UiCommand.ClientPointer(ptr_ev, ts_ns) => {
                                                var delay_ms: u64 = 0u64;
                                                if smoke_mode && (ctrl.query_gen == 0u64 || ctrl.query_gen >= 4u64) {
                                                    delay_ms = 35u64;
                                                }
                                                let step = app.dispatch_client_pointer_and_paint(ctrl, ptr_ev, delay_ms);
                                                if step.start_search {
                                                    app.cancel_active_search(active_search~);
                                                    let req = app.SearchRequest {
                                                        gen: step.search_gen,
                                                        query: ctrl.clone_query(),
                                                        only_io: ctrl.only_io(),
                                                        delay_ms: step.search_delay_ms,
                                                    };
                                                    let t = go@search_loop {
                                                        return app.run_chunked_search(req, catalog, is_gen_active, on_chunk, metrics, 500);
                                                    };
                                                    active_search = Option.Some(t);
                                                }
                                                publish_win32_frame(ctrl, bridge, false, ts_ns)
                                            }
                                            UiCommand.WheelScroll(delta_y, ts_ns) => {
                                                let (lx, ly) = ctrl.list_view_center();
                                                let _ = app.dispatch_and_paint(
                                                    ctrl,
                                                    input.InputEvent.Wheel(lx, ly, delta_y),
                                                    0u64,
                                                );
                                                publish_win32_frame(ctrl, bridge, false, ts_ns)
                                            }
                                            UiCommand.Resize(rw, rh, ts_ns) => {
                                                let _ = app.resize_and_paint(ctrl, rw, rh);
                                                publish_win32_frame(ctrl, bridge, false, ts_ns)
                                            }
                                            UiCommand.CloseWindow() => {
                                                app.begin_close(ctrl);
                                                app.cancel_active_search(active_search~);
                                                break;
                                            }
                                        }
                                    }
                                };
                            }
                            app.cancel_active_search(active_search~)
                        }
                    }

                    out.tasks_started = metrics.tasks_started;
                    out.tasks_finished = metrics.tasks_finished;
                    out.tasks_cancelled = metrics.tasks_cancelled;
                    out.interleaved_inputs = ctrl.interleaved_inputs_during_search;
                    out.stale_applied = ctrl.stale_applied;
                    out.zorder_clip_ok = ctrl.zorder_clip_ok;

                    app.unmount_all(ctrl);
                    out.mounted = host.lifecycle.mounted;
                    out.unmounted = host.lifecycle.unmounted;
                    out.lifecycle_balanced = host.lifecycle.is_balanced();
                }
                return out;
            };

            var latest_frame: Win32FramePacket = bridge.snap_chan.recv() match {
                Option.Some(f) => f,
                Option.None() => {
                    ui_chan.close();
                    let _ = ui_task.wait();
                    let _ = registered;
                    return 13;
                }
            };
            set_window_title(window.raw, latest_frame.title_text^);

            var timer_active = false;
            var frame_painted = false;
            var client_w: i64 = init_w;
            var client_h: i64 = init_h;
            var pending_input_ts_ns: u64 = 0u64;
            var pending_during_search = false;
            var smoke_stage: i32 = 0;
            var smoke_ticks: i32 = 0;
            var saw_gen1_in_flight = false;

            unsafe {
                let show_cmd = if smoke_mode { 4 } else { 5 };
                let _ = ShowWindow(window.raw, show_cmd);
                let _ = InvalidateRect(window.raw, c_null(), 0);
                if smoke_mode {
                    let _ = SetTimer(window.raw, 1usize, 16u32, c_null());
                    timer_active = true;
                }
            }

            var message = WinMessage {
                window: c_null(), message: 0, wparam: 0, lparam: 0,
                time: 0, point: WinPoint { x: 0, y: 0 }, private_data: 0,
            };

            loop {
                var available: i32 = 0;
                unsafe {
                    available = GetMessageW(message~, c_null(), 0, 0);
                }
                if available == -1 {
                    exit_code = 15;
                    let _ = ui_chan.send(UiCommand.CloseWindow());
                    ui_chan.close();
                    break;
                }
                if available == 0 {
                    exit_code = i32(message.wparam);
                    let _ = ui_chan.send(UiCommand.CloseWindow());
                    ui_chan.close();
                    break;
                }

                let msg = message.message;
                var should_close = false;
                var pending_cmd: Option<UiCommand> = Option.None();
                var forward_default = false;

                if msg == 15 {
                    if paint_dib_frame(window.raw, latest_frame^) {
                        painted_frames += 1;
                        frame_painted = true;
                        if smoke_mode && pending_input_ts_ns > 0u64 {
                            let now = time.monotonic_ns();
                            let elapsed = if now >= pending_input_ts_ns { now - pending_input_ts_ns } else { 0u64 };
                            win32_coalesced_input_to_endpaint.record(elapsed, pending_during_search);
                            pending_input_ts_ns = 0u64;
                            pending_during_search = false;
                        }
                    }
                } else if msg == 258 {
                    let ts = if smoke_mode { time.monotonic_ns() } else { 0u64 };
                    if message.wparam == 8 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Backspace(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 32 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Space(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam >= 33 && message.wparam <= 126 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Char(u8(message.wparam)), input.Modifiers.none()),
                            ts,
                        ));
                    }
                } else if msg == 256 {
                    let ts = if smoke_mode { time.monotonic_ns() } else { 0u64 };
                    if message.wparam == 27 {
                        should_close = true;
                    } else if message.wparam == 9 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 13 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Enter(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 32 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Space(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 8 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.Backspace(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 37 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.ArrowLeft(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 38 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.ArrowUp(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 39 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.ArrowRight(), input.Modifiers.none()),
                            ts,
                        ));
                    } else if message.wparam == 40 {
                        pending_cmd = Option.Some(UiCommand.Input(
                            input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()),
                            ts,
                        ));
                    } else {
                        forward_default = true;
                    }
                } else if msg == 522 {
                    // WM_MOUSEWHEEL targets logical list_view_center() inside ui_task (does not use client lparam).
                    let ts = if smoke_mode { time.monotonic_ns() } else { 0u64 };
                    let raw_delta = (message.wparam >> 16) & 65535;
                    let signed_delta = if raw_delta >= 32768 { raw_delta - 65536 } else { raw_delta };
                    let step = if signed_delta > 0 { -72 } else { 72 };
                    pending_cmd = Option.Some(UiCommand.WheelScroll(step, ts));
                } else if msg == 512 {
                    let cx = unpack_signed_i16(message.lparam);
                    let cy = unpack_signed_i16(message.lparam >> 16);
                    pending_cmd = Option.Some(UiCommand.ClientPointer(
                        app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Move(),
                            client_x: cx,
                            client_y: cy,
                            client_w: client_w,
                            client_h: client_h,
                        },
                        0u64,
                    ));
                } else if msg == 513 {
                    let ts = if smoke_mode { time.monotonic_ns() } else { 0u64 };
                    let cx = unpack_signed_i16(message.lparam);
                    let cy = unpack_signed_i16(message.lparam >> 16);
                    if smoke_mode && smoke_stage == 4 && latest_frame.width == 420 && latest_frame.height == 260 && client_w == 600 && client_h == 360 {
                        saw_stale_frame_during_race_click = true;
                    }
                    pending_cmd = Option.Some(UiCommand.ClientPointer(
                        app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Down(0),
                            client_x: cx,
                            client_y: cy,
                            client_w: client_w,
                            client_h: client_h,
                        },
                        ts,
                    ));
                } else if msg == 514 {
                    let ts = if smoke_mode { time.monotonic_ns() } else { 0u64 };
                    let cx = unpack_signed_i16(message.lparam);
                    let cy = unpack_signed_i16(message.lparam >> 16);
                    pending_cmd = Option.Some(UiCommand.ClientPointer(
                        app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Up(0),
                            client_x: cx,
                            client_y: cy,
                            client_w: client_w,
                            client_h: client_h,
                        },
                        ts,
                    ));
                } else if msg == 5 {
                    let new_w = message.lparam & 65535;
                    let new_h = (message.lparam >> 16) & 65535;
                    if new_w > 0 && new_h > 0 {
                        client_w = new_w;
                        client_h = new_h;
                    }
                    pending_cmd = Option.Some(UiCommand.Resize(new_w, new_h, 0u64));
                } else if msg == 32769 {
                    if message.wparam > 0 && message.lparam > 0 {
                        client_w = message.wparam;
                        client_h = message.lparam;
                    }
                    pending_cmd = Option.Some(UiCommand.Resize(message.wparam, message.lparam, 0u64));
                } else if msg == 16 || msg == 32770 {
                    should_close = true;
                } else if msg == 32771 || msg == 275 {
                    var got_updates = false;
                    loop {
                        bridge.snap_chan.try_recv() match {
                            Option.None() => { break; }
                            Option.Some(next_frame) => {
                                if smoke_mode && next_frame.input_ts_ns > 0u64 && pending_input_ts_ns == 0u64 {
                                    pending_input_ts_ns = next_frame.input_ts_ns;
                                    pending_during_search = next_frame.searching;
                                }
                                if smoke_mode && smoke_stage == 1 && next_frame.in_flight_batch && next_frame.query_gen == 1u64 && next_frame.searching {
                                    saw_gen1_in_flight = true;
                                }
                                if smoke_mode && smoke_stage == 6 && final_search_gen > 0u64 && next_frame.in_flight_batch && next_frame.query_gen == final_search_gen && next_frame.searching {
                                    saw_final_gen_batch_in_flight = true;
                                }
                                latest_frame = next_frame;
                                got_updates = true;
                            }
                        };
                    }
                    if got_updates {
                        frame_painted = false;
                        set_window_title(window.raw, latest_frame.title_text^);
                        unsafe { let _ = InvalidateRect(window.raw, c_null(), 0); }
                    }

                    if smoke_mode {
                        if msg == 275 {
                            smoke_ticks += 1;
                        }
                        if smoke_ticks > 600 {
                            exit_code = 99;
                            should_close = true;
                        } else if smoke_stage == 0 {
                            if frame_painted {
                                // Verify shrunk-window `client_to_logical` scaling (300x200 -> 420x260 Clear center).
                                let (shrunk_lx, shrunk_ly) = app.client_to_logical(262, 22, 300, 200, 420, 260);
                                let shrunk_geom = app.compute_frame_geometry(300, 200);
                                let scaling_ok = shrunk_lx == 367 && shrunk_geom.clear_button.contains(shrunk_lx, shrunk_ly) && !shrunk_geom.clear_button.contains(262, 22);
                                let row0_init_ok = latest_frame.row0_item_id == 0 && app.string_eq_bytes(latest_frame.row0_label^, "item_0 [ui]");
                                if !scaling_ok || !row0_init_ok || latest_frame.match_count != 10000 || latest_frame.checksum == 0u64 || !latest_frame.zorder_clip_ok {
                                    exit_code = 31;
                                    should_close = true;
                                } else {
                                    let (scx, scy) = app.logical_to_client(
                                        latest_frame.search_cx,
                                        latest_frame.search_cy,
                                        client_w,
                                        client_h,
                                        latest_frame.width,
                                        latest_frame.height,
                                    );
                                    let slp = pack_lparam(scx, scy);
                                    unsafe {
                                        let _ = PostMessageW(window.raw, 513, 0, slp);
                                        let _ = PostMessageW(window.raw, 514, 0, slp);
                                        let _ = PostMessageW(window.raw, 258, 52, 0);
                                    }
                                    smoke_stage = 1;
                                }
                            }
                        } else if smoke_stage == 1 {
                            if saw_gen1_in_flight && latest_frame.searching && latest_frame.query_gen == 1u64 {
                                // Interleave WM_MOUSEWHEEL and superseding WM_CHAR('2') while gen=1 is actively running!
                                unsafe {
                                    let _ = PostMessageW(window.raw, 522, 65416 << 16, 0);
                                    let _ = PostMessageW(window.raw, 258, 50, 0);
                                }
                                smoke_stage = 2;
                            }
                        } else if smoke_stage == 2 {
                            if frame_painted && !latest_frame.searching && latest_frame.query_gen >= 2u64 {
                                let row0_42_ok = latest_frame.row0_item_id == 42 && app.string_eq_bytes(latest_frame.row0_label^, "item_42 [io]");
                                if !app.string_eq_bytes(latest_frame.query^, "42") || latest_frame.match_count != 111 || latest_frame.interleaved_inputs < 1 || !row0_42_ok {
                                    exit_code = 33;
                                    should_close = true;
                                } else {
                                    // Click visible row 0 via real WM_LBUTTONDOWN + WM_LBUTTONUP -> must select item ID 42 (NOT 0!).
                                    let (rcx, rcy) = app.logical_to_client(
                                        latest_frame.row0_cx,
                                        latest_frame.row0_cy,
                                        client_w,
                                        client_h,
                                        latest_frame.width,
                                        latest_frame.height,
                                    );
                                    let rlp = pack_lparam(rcx, rcy);
                                    unsafe {
                                        let _ = PostMessageW(window.raw, 513, 0, rlp);
                                        let _ = PostMessageW(window.raw, 514, 0, rlp);
                                    }
                                    smoke_stage = 20;
                                }
                            }
                        } else if smoke_stage == 20 {
                            if frame_painted && latest_frame.selected_item_id == 42 {
                                smoke_selected_item_id = latest_frame.selected_item_id;
                                // Clicking row 0 focused ListViewWidget; Tab x2 -> TextInput -> CheckboxWidget, Space -> toggle "Only [io]" (gen=3).
                                unsafe {
                                    let _ = PostMessageW(window.raw, 256, 9, 0);
                                    let _ = PostMessageW(window.raw, 256, 9, 0);
                                    let _ = PostMessageW(window.raw, 256, 32, 0);
                                }
                                smoke_stage = 3;
                            }
                        } else if smoke_stage == 3 {
                            if frame_painted && !latest_frame.searching && latest_frame.query_gen >= 3u64 {
                                if !app.string_eq_bytes(latest_frame.query^, "42") || !latest_frame.only_io || latest_frame.match_count != 28 || latest_frame.row0_item_id != 42 {
                                    exit_code = 34;
                                    should_close = true;
                                } else {
                                    // First settle at 420x260 so `latest_frame` is guaranteed 420x260 before testing
                                    // the live async `WM_SIZE(600, 360)` + immediate `Clear` click race.
                                    let shrink_lp = pack_lparam(420, 260);
                                    unsafe {
                                        let _ = PostMessageW(window.raw, 5, 0, shrink_lp);
                                    }
                                    smoke_stage = 30;
                                }
                            }
                        } else if smoke_stage == 30 {
                            if frame_painted && latest_frame.width == 420 && latest_frame.height == 260 {
                                race_clear_before = latest_frame.clear_callbacks;
                                race_toggle_before = latest_frame.toggle_callbacks;
                                saw_stale_frame_during_race_click = false;
                                // Live async resize-race regression: post WM_SIZE(600, 360) IMMEDIATELY followed
                                // by WM_MOUSEMOVE/WM_LBUTTONDOWN/WM_LBUTTONUP at Clear center (547, 28) WITHOUT
                                // waiting for a 600x360 frame to return (`latest_frame` is still 420x260).
                                // UI-task-side conversion must hit "Clear" (gen=4) and must NOT toggle "[io]"!
                                let resize_lp = pack_lparam(600, 360);
                                let clear_lp = pack_lparam(547, 28);
                                unsafe {
                                    let _ = PostMessageW(window.raw, 5, 0, resize_lp);
                                    let _ = PostMessageW(window.raw, 512, 0, clear_lp);
                                    let _ = PostMessageW(window.raw, 513, 0, clear_lp);
                                    let _ = PostMessageW(window.raw, 514, 0, clear_lp);
                                }
                                smoke_stage = 4;
                            }
                        } else if smoke_stage == 4 {
                            if frame_painted && !latest_frame.searching && latest_frame.query_gen >= 4u64 && latest_frame.width == 600 && latest_frame.height == 360 {
                                let clear_not_io_ok = saw_stale_frame_during_race_click && latest_frame.clear_callbacks == race_clear_before + 1 && latest_frame.toggle_callbacks == race_toggle_before;
                                if !clear_not_io_ok || !app.string_eq_bytes(latest_frame.query^, "") || latest_frame.only_io || latest_frame.match_count != 10000 {
                                    exit_code = 35;
                                    should_close = true;
                                } else {
                                    smoke_resize_race_ok = true;
                                    // Scroll the 10,000-item ListViewWidget with WM_MOUSEWHEEL.
                                    unsafe {
                                        let _ = PostMessageW(window.raw, 522, 65416 << 16, 0);
                                    }
                                    smoke_stage = 5;
                                }
                            }
                        } else if smoke_stage == 5 {
                            if frame_painted && latest_frame.list_scroll_y > 0 && latest_frame.tasks_started == latest_frame.tasks_finished {
                                // Click TextInputWidget and start slow `'9'` search, then cancel in-flight on WM_CLOSE.
                                pre_close_cancelled = latest_frame.tasks_cancelled;
                                final_search_gen = latest_frame.query_gen + 1u64;
                                saw_final_gen_batch_in_flight = false;
                                close_posted = false;
                                let (scx, scy) = app.logical_to_client(
                                    latest_frame.search_cx,
                                    latest_frame.search_cy,
                                    client_w,
                                    client_h,
                                    latest_frame.width,
                                    latest_frame.height,
                                );
                                let slp = pack_lparam(scx, scy);
                                unsafe {
                                    let _ = PostMessageW(window.raw, 513, 0, slp);
                                    let _ = PostMessageW(window.raw, 514, 0, slp);
                                    let _ = PostMessageW(window.raw, 258, 57, 0);
                                }
                                smoke_stage = 6;
                            }
                        } else if smoke_stage == 6 {
                            if saw_final_gen_batch_in_flight && latest_frame.searching && latest_frame.query_gen == final_search_gen && app.string_eq_bytes(latest_frame.query^, "9") {
                                close_posted = true;
                                unsafe {
                                    let _ = PostMessageW(window.raw, 16, 0, 0);
                                }
                                smoke_stage = 7;
                            } else if latest_frame.query_gen >= final_search_gen && !latest_frame.searching {
                                exit_code = 38;
                                should_close = true;
                            }
                        }
                    }
                } else {
                    forward_default = true;
                }

                pending_cmd match {
                    Option.None() => {}
                    Option.Some(cmd) => {
                        let _ = ui_chan.send(cmd);
                    }
                };

                if forward_default {
                    unsafe {
                        let _ = TranslateMessage(message^);
                        let _ = DispatchMessageW(message^);
                    }
                }

                if should_close {
                    if timer_active {
                        unsafe { let _ = KillTimer(window.raw, 1usize); }
                        timer_active = false;
                    }
                    let _ = ui_chan.send(UiCommand.CloseWindow());
                    ui_chan.close();
                    break;
                }
            }

            summary = ui_task.wait();
        }

        let _ = registered;
    }

    if exit_code != 0 { return exit_code; }
    if !summary.lifecycle_balanced || summary.mounted != 5 || summary.unmounted != 5 { return 81; }
    if summary.tasks_started != summary.tasks_finished { return 82; }
    if summary.stale_applied != 0 || !summary.zorder_clip_ok { return 83; }

    if smoke_mode {
        if !saw_final_gen_batch_in_flight { return 84; }
        if !close_posted { return 85; }
        if summary.tasks_cancelled <= pre_close_cancelled { return 86; }
        if summary.tasks_started < 5 { return 87; }
        if painted_frames < 5 { return 88; }
        if smoke_selected_item_id != 42 { return 90; }
        if !smoke_resize_race_ok { return 91; }
        let sample_count = win32_coalesced_input_to_endpaint.count();
        let p50 = win32_coalesced_input_to_endpaint.p50_us();
        let p95 = win32_coalesced_input_to_endpaint.p95_us();
        if sample_count < 4 || p50 < 0 || p95 < p50 { return 89; }

        let _ = io.print("ZUI_INTEGRATED_WIN32_OK final_in_flight=1 resize_race_ok=1 painted=");
        let _ = io.print_i64(painted_frames);
        let _ = io.print(" cancelled=");
        let _ = io.print_i64(summary.tasks_cancelled);
        let _ = io.print(" started=");
        let _ = io.print_i64(summary.tasks_started);
        let _ = io.print(" finished=");
        let _ = io.print_i64(summary.tasks_finished);
        let _ = io.print(" mounted=");
        let _ = io.print_i64(summary.mounted);
        let _ = io.print(" unmounted=");
        let _ = io.print_i64(summary.unmounted);
        let _ = io.print(" selected_item_id=");
        let _ = io.print_i64(smoke_selected_item_id);
        let _ = io.print(" coalesced_input_to_endpaint_samples=");
        let _ = io.print_i64(sample_count);
        let _ = io.print(" coalesced_input_to_endpaint_p50_us=");
        let _ = io.print_i64(p50);
        let _ = io.print(" coalesced_input_to_endpaint_p95_us=");
        let _ = io.println_i64(p95);
    }

    return 0;
}
