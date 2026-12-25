// Windows GDI interactive host for the ZIL 0.10 Virtual List with Async Search.
// Wired directly to the EXACT SAME `event_loop.AppController<@c>`, `Viewport<@c>`,
// `Pool<RowWidget<@c>>`, `Vec<dyn Widget@w>`, `(dyn Fn^)@w` callbacks, and
// chunked async `search.run_chunked_search` engine as headless `main.zil`.
//
// Concurrency architecture:
// - The main Win32 OS thread owns `HWND` and pumps `GetMessageW` STRICTLY OUTSIDE
//   `serial @w {}` so OS message waiting NEVER holds the `serial @w` execution token.
// - A structured `ui_task` owns window scope `w:` and runs `serial @w {}`, driving
//   `AppController@w`, chrome widgets, callbacks, and cooperative chunked search tasks
//   with zero atomics, zero `Mutex`, and zero search-result channel marshaling.
// - Supports interactive desktop execution as well as deterministic automated Win32
//   message-pump smoke testing when `ZIL_ZUI_WIN32_SMOKE=1` is set in the environment.

import std.env;
import std.io;
import std.string;
import std.task;
import std.ui_layout;
import event_loop;
import layout;
import model;
import search;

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
extern "C" fn FillRect(dc: c_handle, area: WinRect^&, brush: c_handle) -> i32;
extern "C" fn CreateSolidBrush(color: i32) -> c_handle;
extern "C" fn DeleteObject(value: c_handle) -> i32;
extern "C" fn CreateFontW(
    height: i32, width: i32, escapement: i32, orientation: i32,
    weight: i32, italic: i32, underline: i32, strikeout: i32, charset: i32,
    precision: i32, clip: i32, quality: i32, pitch: i32, face: u8^&,
) -> c_handle;
extern "C" fn SelectObject(dc: c_handle, object: c_handle) -> c_handle;
extern "C" fn SetBkMode(dc: c_handle, mode: i32) -> i32;
extern "C" fn SetTextColor(dc: c_handle, color: i32) -> i32;
extern "C" fn TextOutW(dc: c_handle, x: i32, y: i32, text: u8^&, units: i32) -> i32;
extern "C" fn GetCursor() -> c_handle;

// Encodes ASCII bytes into NUL-terminated UTF-16LE bytes for Win32 `*W` APIs.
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

fn draw_ascii(dc: c_handle, x: i32, y: i32, text: [u8]^) {
    let wide = encode_utf16_ascii(text);
    let view = wide.as_slice();
    unsafe {
        let _ = TextOutW(dc, x, y, view[0]^, i32(text.len()));
    }
}

fn set_window_title(window: c_handle, title: string.String^) {
    let wide = encode_utf16_ascii(string.as_bytes(title));
    let view = wide.as_slice();
    unsafe {
        let _ = SetWindowTextW(window, view[0]^);
    }
}

fn to_win_rect(r: ui_layout.Rect) -> WinRect {
    return WinRect {
        left: i32(r.x),
        top: i32(r.y),
        right: i32(r.x + r.width),
        bottom: i32(r.y + r.height),
    };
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

struct GdiObject { raw: c_handle, }
impl Drop for GdiObject {
    fn drop(self~) { unsafe { let _ = DeleteObject(self.raw); } }
}

// Immutable frame snapshot published from the `serial @w {}` controller to the
// Win32 OS thread so `WM_PAINT` and smoke assertions never touch `@w` directly.
struct Win32FrameUpdate {
    pub snap: event_loop.RenderSnapshot,
    pub scroll_y: i64,
    pub first_id: i64,
    pub second_id: i64,
    pub last_id: i64,
    pub row1_click_x: i64,
    pub row1_click_y: i64,
    pub clicks: i64,
    pub last_match_pos: i64,
    pub last_item_id: i64,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
    pub in_flight_batch: bool,
}

struct Win32RunSummary {
    pub stale_ok: bool,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
}

// `@app`-resident frame-publication bridge so `@w` callbacks inside `serial @w {}`
// never capture stack borrows.
struct Win32Bridge {
    pub snap_chan: task.Chan<Win32FrameUpdate>,
    pub window_raw: c_handle,
}

// Publishes an immutable `Win32FrameUpdate` from `serial @w {}` to the Win32 OS thread
// without blocking and wakes `GetMessageW` via `WM_APP_FRAME (32771)`.
fn publish_win32_frame<@a, @w>(
    ctrl: event_loop.AppController<@a>@w,
    catalog: model.Catalog@a,
    bridge: Win32Bridge@a,
    sel_log: event_loop.SelectionLog@w,
    metrics: search.SearchMetrics@w,
    in_flight_batch: bool,
) {
    let snap = ctrl.render_snapshot(catalog.items^);
    var first_id: i64 = -1;
    var second_id: i64 = -1;
    var last_id: i64 = -1;
    let match_len = ctrl.matches.len();
    if match_len >= 2 {
        first_id = ctrl.matches.at(0).*;
        second_id = ctrl.matches.at(1).*;
        last_id = ctrl.matches.at(match_len - 1).*;
    }
    let (r1x, r1y) = ctrl.row_click_center(1);
    let frame = Win32FrameUpdate {
        snap: snap,
        scroll_y: ctrl.scroll_y,
        first_id: first_id,
        second_id: second_id,
        last_id: last_id,
        row1_click_x: r1x,
        row1_click_y: r1y,
        clicks: sel_log.clicks,
        last_match_pos: sel_log.last_match_pos,
        last_item_id: sel_log.last_item_id,
        tasks_started: metrics.started(),
        tasks_finished: metrics.finished(),
        tasks_cancelled: metrics.cancelled(),
        in_flight_batch: in_flight_batch,
    };
    let rem = bridge.snap_chan.try_send(frame);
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

// Paints the entire virtualized list directly from `AppController.render_snapshot`:
//   - Search bar with live multi-character `query` text
//   - Status badge (`"Searching..."` or `"N matches"`)
//   - Materialized visible rows directly from `Viewport<@app>` (`"item_42 [io]"`, `"item_420 [ui]"`, ...)
//   - Selected row highlight, proportional scrollbar track/thumb, and status footer.
fn paint_from_snapshot(window: c_handle, snap: event_loop.RenderSnapshot^) {
    var paint = WinPaint {
        dc: c_null(), erase: 0,
        area: WinRect { left: 0, top: 0, right: 0, bottom: 0 },
        restore: 0, update: 0,
        reserved: [0u8,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
    };
    unsafe {
        let dc = BeginPaint(window, paint~);
        if dc == c_null() { PostQuitMessage(21); return; }

        let raw_bg = CreateSolidBrush(0x00F6F6F8);
        let raw_bar = CreateSolidBrush(0x00E8ECF2);
        let raw_query = CreateSolidBrush(0x00FFFFFF);
        let badge_color = if snap.searching { 0x00C6E8FF } else { 0x00D8F3DC };
        let raw_badge = CreateSolidBrush(badge_color);
        let raw_row_a = CreateSolidBrush(0x00FFFFFF);
        let raw_row_b = CreateSolidBrush(0x00F2F4F8);
        let raw_sel = CreateSolidBrush(0x00FFE3C2);
        let raw_track = CreateSolidBrush(0x00DCDFE6);
        let raw_thumb = CreateSolidBrush(0x008A94A6);
        let missing_a = raw_bg == c_null() || raw_bar == c_null() || raw_query == c_null() || raw_badge == c_null();
        let missing_b = raw_row_a == c_null() || raw_row_b == c_null() || raw_sel == c_null();
        let missing_c = raw_track == c_null() || raw_thumb == c_null();
        if missing_a || missing_b || missing_c {
            if raw_bg != c_null() { let _ = DeleteObject(raw_bg); }
            if raw_bar != c_null() { let _ = DeleteObject(raw_bar); }
            if raw_query != c_null() { let _ = DeleteObject(raw_query); }
            if raw_badge != c_null() { let _ = DeleteObject(raw_badge); }
            if raw_row_a != c_null() { let _ = DeleteObject(raw_row_a); }
            if raw_row_b != c_null() { let _ = DeleteObject(raw_row_b); }
            if raw_sel != c_null() { let _ = DeleteObject(raw_sel); }
            if raw_track != c_null() { let _ = DeleteObject(raw_track); }
            if raw_thumb != c_null() { let _ = DeleteObject(raw_thumb); }
            let _ = EndPaint(window, paint^);
            PostQuitMessage(22);
            return;
        }
        let bg_brush = GdiObject { raw: raw_bg };
        let bar_brush = GdiObject { raw: raw_bar };
        let query_brush = GdiObject { raw: raw_query };
        let badge_brush = GdiObject { raw: raw_badge };
        let row_a_brush = GdiObject { raw: raw_row_a };
        let row_b_brush = GdiObject { raw: raw_row_b };
        let sel_brush = GdiObject { raw: raw_sel };
        let track_brush = GdiObject { raw: raw_track };
        let thumb_brush = GdiObject { raw: raw_thumb };

        let font_name = encode_utf16_ascii("Segoe UI");
        let font_view = font_name.as_slice();
        let raw_font = CreateFontW(
            -16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0,
            font_view[0]^,
        );
        if raw_font == c_null() {
            let _ = EndPaint(window, paint^);
            PostQuitMessage(24);
            return;
        }
        let font = GdiObject { raw: raw_font };
        let old_font = SelectObject(dc, font.raw);
        let _ = FillRect(dc, paint.area^, bg_brush.raw);
        let _ = SetBkMode(dc, 1);
        let _ = SetTextColor(dc, 0x0024292F);

        let sb_r = to_win_rect(snap.frame.search_bar);
        let qb_r = to_win_rect(snap.frame.query_box);
        let bd_r = to_win_rect(snap.frame.status_badge);
        let ft_r = to_win_rect(snap.frame.footer_bar);
        let tr_r = to_win_rect(snap.frame.scrollbar_track);
        let th_r = to_win_rect(snap.frame.scrollbar_thumb);
        let _ = FillRect(dc, sb_r^, bar_brush.raw);
        let _ = FillRect(dc, qb_r^, query_brush.raw);
        let _ = FillRect(dc, bd_r^, badge_brush.raw);
        let _ = FillRect(dc, ft_r^, bar_brush.raw);
        let _ = FillRect(dc, tr_r^, track_brush.raw);
        let _ = FillRect(dc, th_r^, thumb_brush.raw);

        var q_display = model.make_string("Search: ");
        let _ = string.append(q_display~, string.as_bytes(snap.query^), model.string_byte_limit());
        draw_ascii(
            dc,
            i32(snap.frame.query_box.x + 10),
            i32(snap.frame.query_box.y + 12),
            string.as_bytes(q_display^),
        );
        draw_ascii(
            dc,
            i32(snap.frame.status_badge.x + 10),
            i32(snap.frame.status_badge.y + 12),
            string.as_bytes(snap.status_text^),
        );

        // Render every live materialized visible RowWidget from `Viewport<@app>`.
        var i: i64 = 0;
        while i < snap.visible_rows.len() {
            let row = snap.visible_rows.at(i);
            let rr = to_win_rect(row.bounds);
            var brush = row_b_brush.raw;
            if row.selected {
                brush = sel_brush.raw;
            } else if row.match_pos % 2 == 0 {
                brush = row_a_brush.raw;
            }
            let _ = FillRect(dc, rr^, brush);
            draw_ascii(dc, rr.left + 12, rr.top + 6, string.as_bytes(row.label^));
            i += 1;
        }

        draw_ascii(
            dc,
            i32(snap.frame.footer_bar.x + 12),
            i32(snap.frame.footer_bar.y + 6),
            string.as_bytes(snap.footer_text^),
        );

        let _ = SelectObject(dc, old_font);
        let _ = EndPaint(window, paint^);
    }
}

// Thin static Win32 window procedure bridging synchronous OS notifications
// (`WM_SIZE`, `WM_CLOSE`, `WM_ERASEBKGND`) into the main event loop's queue.
// Contains zero application state or business logic.
fn vlist_wnd_proc(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i64 {
    unsafe {
        if message == 5 {
            // WM_SIZE -> WM_APP_RESIZED (32769)
            let new_w = lparam & 65535;
            let new_h = (lparam >> 16) & 65535;
            let _ = PostMessageW(window, 32769, new_w, new_h);
            return 0;
        }
        if message == 20 {
            // WM_ERASEBKGND: paint_from_snapshot fills entire client area.
            return 1;
        }
        if message == 16 {
            // WM_CLOSE -> WM_APP_CLOSE (32770) for orderly async cancellation & teardown.
            let _ = PostMessageW(window, 32770, 0, 0);
            return 0;
        }
        if message == 2 {
            // WM_DESTROY
            return 0;
        }
        return DefWindowProcW(window, message, wparam, lparam);
    }
}

fn main() -> i32 {
    let smoke_mode = is_smoke_mode();

    var exit_code: i32 = 0;
    var rows_created: i64 = 0;
    var rows_destroyed: i64 = 0;
    var summary = Win32RunSummary {
        stale_ok: true,
        tasks_started: 0,
        tasks_finished: 0,
        tasks_cancelled: 0,
    };
    var pre_close_cancelled: i64 = 0;
    var final_search_gen: u64 = 0u64;
    var saw_final_gen_batch_in_flight: bool = false;
    var close_posted: bool = false;

    let ui_chan = task.Chan::<event_loop.UiEvent>.new(64i64);

    app: {
        let counters = model.RowCounters.new()@app;

        let class_name = encode_utf16_ascii("ZIL.ZUI.VirtualList.Host");
        let init_title = encode_utf16_ascii("ZIL 0.10 Virtual List - All 10000 Items");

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
                    procedure: c_callback(vlist_wnd_proc),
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
                        800,
                        560,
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
        let catalog = model.Catalog {
            items: model.build_catalog(model.dataset_size()),
        }@app;
        let bridge = Win32Bridge {
            snap_chan: task.Chan::<Win32FrameUpdate>.new(64i64),
            window_raw: window.raw,
        }@app;

        var client = WinRect { left: 0, top: 0, right: 800, bottom: 560 };
        unsafe { let _ = GetClientRect(window.raw, client~); }
        let init_w = if client.right > client.left { i64(client.right - client.left) } else { 800 };
        let init_h = if client.bottom > client.top { i64(client.bottom - client.top) } else { 560 };

        // Structured UI actor task owning window scope `w:` and `serial @w {}`.
        // Runs cooperatively off the Win32 thread so `GetMessageW` NEVER holds
        // the `serial @w` execution token while waiting on OS messages.
        ui_host: {
            let ui_task = go@ui_host {
                var out = Win32RunSummary {
                    stale_ok: true,
                    tasks_started: 0,
                    tasks_finished: 0,
                    tasks_cancelled: 0,
                };
                w: {
                    let ctrl = event_loop.AppController::<@app>.new(catalog.items^, init_w, init_h)@w;
                    ctrl.init_viewport(counters);
                    let metrics = search.SearchMetrics.new()@w;

                    let search_bar_w = model.SearchBarWidget {
                        query_len: 0,
                        match_count: ctrl.match_count(),
                        searching: false,
                        query_gen: 0u64,
                    }@w;
                    let status_bar_w = model.StatusBarWidget {
                        rows_alive: ctrl.live_rows(),
                        total_matches: ctrl.match_count(),
                        selected_item: -1,
                        query_gen: 0u64,
                    }@w;
                    var chrome_widgets = Vec::<dyn model.Widget@w>.new();
                    chrome_widgets.push(search_bar_w);
                    chrome_widgets.push(status_bar_w);
                    let chrome = event_loop.ChromeStrip {
                        search_bar: search_bar_w,
                        status_bar: status_bar_w,
                        widgets: chrome_widgets,
                    }@w;

                    let sel_log = event_loop.SelectionLog.new()@w;
                    let row_score_fn: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                        return pos * 1000 + item_id;
                    })@w;
                    let on_row_select: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                        let score = row_score_fn(pos, item_id);
                        sel_log.clicks += 1;
                        sel_log.last_match_pos = pos;
                        sel_log.last_item_id = item_id;
                        sel_log.last_checksum = score;
                        return score;
                    })@w;

                    let is_gen_active: (dyn Fn^(u64) -> bool)@w = (move (gen: u64) -> bool => {
                        return ctrl.is_gen_active(gen);
                    })@w;
                    let on_chunk: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w = (move (gen: u64, batch: Vec<i64>, done: bool) -> bool => {
                        let applied = event_loop.apply_search_chunk(ctrl, gen, batch, done, counters, chrome);
                        if applied {
                            publish_win32_frame(ctrl, catalog, bridge, sel_log, metrics, !done);
                        }
                        return applied;
                    })@w;
                    let _ = event_loop.refresh_view(ctrl, chrome);
                    publish_win32_frame(ctrl, catalog, bridge, sel_log, metrics, false);

                    serial @w {
                        search_loop: {
                            var active_search: Option<Task<@search_loop, bool>> = Option.None();
                            loop {
                                ui_chan.recv() match {
                                    Option.None() => { break; }
                                    Option.Some(ev) => {
                                        let delay_ms: u64 = if smoke_mode && ctrl.query_gen >= 4u64 { 25u64 } else { 0u64 };
                                        let outcome = ctrl.dispatch(ev, counters, delay_ms);
                                        event_loop.notify_selection_if_hit(outcome, on_row_select);
                                        let _ = event_loop.refresh_view(ctrl, chrome);

                                        if outcome.start_search {
                                            event_loop.cancel_active_search(active_search~);
                                            let req = search.SearchRequest {
                                                gen: outcome.search_gen,
                                                query: ctrl.clone_query(),
                                                delay_ms: outcome.search_delay_ms,
                                            };
                                            let t = go@search_loop {
                                                return search.run_chunked_search(req, catalog, is_gen_active, on_chunk, metrics, 500);
                                            };
                                            active_search = Option.Some(t);
                                        }

                                        if outcome.needs_repaint {
                                            publish_win32_frame(ctrl, catalog, bridge, sel_log, metrics, false);
                                        }

                                        if outcome.should_close {
                                            event_loop.cancel_active_search(active_search~);
                                            break;
                                        }
                                    }
                                };
                            }
                            event_loop.cancel_active_search(active_search~)
                        }
                    }

                    out.stale_ok = ctrl.stale_ok;
                    out.tasks_started = metrics.started();
                    out.tasks_finished = metrics.finished();
                    out.tasks_cancelled = metrics.cancelled();
                    // Exiting `w:` destroys `ctrl` (`Viewport<@app>` + every surviving `RowWidget`),
                    // scope-allocated chrome widgets, and `(dyn Fn^)@w` callbacks.
                }
                return out;
            };

            // Receive initial frame before showing the window (strictly outside `serial @w {}`).
            var latest_frame_opt = bridge.snap_chan.recv();
            var latest_frame: Win32FrameUpdate = latest_frame_opt match {
                Option.Some(f) => f,
                Option.None() => {
                    ui_chan.close();
                    let _ = ui_task.wait();
                    let _ = registered;
                    return 13;
                }
            };
            set_window_title(window.raw, latest_frame.snap.title_text^);

            var timer_active: bool = false;
            var smoke_stage: i32 = 0;
            var smoke_ticks: i32 = 0;

            unsafe {
                let show_cmd = if smoke_mode { 4 } else { 5 };
                let _ = ShowWindow(window.raw, show_cmd);
                let _ = InvalidateRect(window.raw, c_null(), 0);
                if smoke_mode {
                    let _ = SetTimer(window.raw, 1usize, 16u32, c_null());
                    timer_active = true;
                }
            }

            // Main Win32 OS message pump — runs STRICTLY OUTSIDE `serial @w {}`!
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
                    let _ = ui_chan.send(event_loop.UiEvent.CloseWindow());
                    ui_chan.close();
                    break;
                }
                if available == 0 {
                    exit_code = i32(message.wparam);
                    let _ = ui_chan.send(event_loop.UiEvent.CloseWindow());
                    ui_chan.close();
                    break;
                }

                let msg = message.message;
                var should_close = false;
                var pending_event: Option<event_loop.UiEvent> = Option.None();
                var forward_default = false;

                if msg == 15 {
                    // WM_PAINT: paint directly from latest immutable snapshot.
                    paint_from_snapshot(window.raw, latest_frame.snap^);
                } else if msg == 258 {
                    // WM_CHAR: multi-character query editing via shared `AppController`.
                    if message.wparam == 8 {
                        pending_event = Option.Some(event_loop.UiEvent.Backspace());
                    } else if message.wparam >= 32 && message.wparam <= 126 {
                        pending_event = Option.Some(event_loop.UiEvent.CharInput(u8(message.wparam)));
                    }
                } else if msg == 256 {
                    // WM_KEYDOWN: navigation keys + Esc; printable keys fall through to TranslateMessage.
                    if message.wparam == 27 {
                        should_close = true;
                    } else if message.wparam == 38 {
                        pending_event = Option.Some(event_loop.UiEvent.ScrollBy(-30));
                    } else if message.wparam == 40 {
                        pending_event = Option.Some(event_loop.UiEvent.ScrollBy(30));
                    } else if message.wparam == 33 {
                        pending_event = Option.Some(event_loop.UiEvent.ScrollBy(-300));
                    } else if message.wparam == 34 {
                        pending_event = Option.Some(event_loop.UiEvent.ScrollBy(300));
                    } else {
                        forward_default = true;
                    }
                } else if msg == 522 {
                    // WM_MOUSEWHEEL: signed high-16-bit wheel delta.
                    let raw_delta = (message.wparam >> 16) & 65535;
                    let signed_delta = if raw_delta >= 32768 { raw_delta - 65536 } else { raw_delta };
                    let step = if signed_delta > 0 { -90 } else { 90 };
                    pending_event = Option.Some(event_loop.UiEvent.ScrollBy(step));
                } else if msg == 514 {
                    // WM_LBUTTONUP: hit-test row via shared `layout.hit_test_row` + `Viewport`.
                    let cx = message.lparam & 65535;
                    let cy = (message.lparam >> 16) & 65535;
                    pending_event = Option.Some(event_loop.UiEvent.ClickAt(cx, cy));
                } else if msg == 5 {
                    // Posted WM_SIZE
                    let new_w = message.lparam & 65535;
                    let new_h = (message.lparam >> 16) & 65535;
                    pending_event = Option.Some(event_loop.UiEvent.Resize(new_w, new_h));
                } else if msg == 32769 {
                    // WM_APP_RESIZED forwarded from vlist_wnd_proc
                    pending_event = Option.Some(event_loop.UiEvent.Resize(message.wparam, message.lparam));
                } else if msg == 16 || msg == 32770 {
                    // WM_CLOSE or WM_APP_CLOSE
                    should_close = true;
                } else if msg == 32771 || msg == 275 {
                    // WM_APP_FRAME (event-driven wake from `serial @w {}`) or WM_TIMER (smoke watchdog):
                    // drain any published snapshots into `latest_frame` and repaint.
                    var got_updates = false;
                    loop {
                        bridge.snap_chan.try_recv() match {
                            Option.None() => { break; }
                            Option.Some(next_frame) => {
                                if smoke_mode && smoke_stage == 8 && final_search_gen > 0u64 && next_frame.in_flight_batch && next_frame.snap.query_gen == final_search_gen && next_frame.snap.searching {
                                    saw_final_gen_batch_in_flight = true;
                                }
                                latest_frame = next_frame;
                                got_updates = true;
                            }
                        };
                    }
                    if got_updates {
                        set_window_title(window.raw, latest_frame.snap.title_text^);
                        unsafe { let _ = InvalidateRect(window.raw, c_null(), 0); }
                    }

                    // Automated Win32 message-pump smoke scenario (`ZIL_ZUI_WIN32_SMOKE=1`).
                    if smoke_mode {
                        if msg == 275 {
                            smoke_ticks += 1;
                        }
                        if smoke_ticks > 600 {
                            exit_code = 99;
                            should_close = true;
                        } else if smoke_stage == 0 {
                            if latest_frame.snap.match_count != 10000 {
                                exit_code = 31;
                                should_close = true;
                            } else if latest_frame.snap.rows_alive < 8 || latest_frame.snap.rows_alive > 28 {
                                exit_code = 32;
                                should_close = true;
                            } else {
                                // Type `'4'` -> real async search for `"4"` (1,111 matches).
                                unsafe { let _ = PostMessageW(window.raw, 258, 52, 0); }
                                smoke_stage = 1;
                            }
                        } else if smoke_stage == 1 {
                            if !latest_frame.snap.searching && latest_frame.snap.query_gen >= 1u64 {
                                if !model.string_eq_bytes(latest_frame.snap.query^, "4") || latest_frame.snap.match_count != 1111 {
                                    exit_code = 33;
                                    should_close = true;
                                } else {
                                    // Type `'2'` -> `"42"` (exact 111 matches `[42, 420, ..., 4299]`).
                                    unsafe { let _ = PostMessageW(window.raw, 258, 50, 0); }
                                    smoke_stage = 2;
                                }
                            }
                        } else if smoke_stage == 2 {
                            if !latest_frame.snap.searching && latest_frame.snap.query_gen >= 2u64 {
                                let ids_ok = latest_frame.snap.match_count == 111 &&
                                    latest_frame.first_id == 42 &&
                                    latest_frame.second_id == 420 &&
                                    latest_frame.last_id == 4299;
                                if !model.string_eq_bytes(latest_frame.snap.query^, "42") || !ids_ok {
                                    exit_code = 34;
                                    should_close = true;
                                } else {
                                    // Press Backspace -> restores `"4"` (1,111 matches).
                                    unsafe { let _ = PostMessageW(window.raw, 258, 8, 0); }
                                    smoke_stage = 3;
                                }
                            }
                        } else if smoke_stage == 3 {
                            if !latest_frame.snap.searching && latest_frame.snap.query_gen >= 3u64 {
                                if !model.string_eq_bytes(latest_frame.snap.query^, "4") || latest_frame.snap.match_count != 1111 {
                                    exit_code = 35;
                                    should_close = true;
                                } else {
                                    // Type `'2'` again -> `"42"` (111 matches).
                                    unsafe { let _ = PostMessageW(window.raw, 258, 50, 0); }
                                    smoke_stage = 4;
                                }
                            }
                        } else if smoke_stage == 4 {
                            if !latest_frame.snap.searching && latest_frame.snap.query_gen >= 4u64 {
                                if !model.string_eq_bytes(latest_frame.snap.query^, "42") || latest_frame.snap.match_count != 111 {
                                    exit_code = 36;
                                    should_close = true;
                                } else {
                                    // Wheel scroll down (-120 -> 65416 << 16).
                                    unsafe { let _ = PostMessageW(window.raw, 522, 65416 << 16, 0); }
                                    smoke_stage = 5;
                                }
                            }
                        } else if smoke_stage == 5 {
                            if latest_frame.scroll_y > 0 {
                                // Wheel scroll back to top (+120 << 16).
                                unsafe { let _ = PostMessageW(window.raw, 522, 120 << 16, 0); }
                                smoke_stage = 6;
                            }
                        } else if smoke_stage == 6 {
                            if latest_frame.scroll_y == 0 {
                                // Click visible row 1 (`item_420`) using real layout coordinates.
                                let lp = (latest_frame.row1_click_y << 16) | (latest_frame.row1_click_x & 65535);
                                unsafe { let _ = PostMessageW(window.raw, 514, 0, lp); }
                                smoke_stage = 7;
                            }
                        } else if smoke_stage == 7 {
                            if latest_frame.clicks >= 1 && latest_frame.tasks_started == latest_frame.tasks_finished {
                                if latest_frame.last_match_pos != 1 || latest_frame.last_item_id != 420 {
                                    exit_code = 37;
                                    should_close = true;
                                } else {
                                    // Trigger an in-flight search (`"429"`) and wait in stage 8 until
                                    // a non-final chunk proves this generation is actively running
                                    // before posting `WM_CLOSE`.
                                    pre_close_cancelled = latest_frame.tasks_cancelled;
                                    final_search_gen = latest_frame.snap.query_gen + 1u64;
                                    saw_final_gen_batch_in_flight = false;
                                    close_posted = false;
                                    unsafe {
                                        let _ = PostMessageW(window.raw, 258, 57, 0);
                                    }
                                    smoke_stage = 8;
                                }
                            }
                        } else if smoke_stage == 8 {
                            if saw_final_gen_batch_in_flight && latest_frame.snap.searching && latest_frame.snap.query_gen == final_search_gen && model.string_eq_bytes(latest_frame.snap.query^, "429") {
                                close_posted = true;
                                unsafe {
                                    let _ = PostMessageW(window.raw, 16, 0, 0);
                                }
                                smoke_stage = 9;
                            } else if latest_frame.snap.query_gen >= final_search_gen && !latest_frame.snap.searching {
                                // Final generation completed before WM_CLOSE could cancel it in-flight.
                                exit_code = 38;
                                should_close = true;
                            }
                        }
                    }
                } else {
                    forward_default = true;
                }

                pending_event match {
                    Option.None() => {}
                    Option.Some(ev) => {
                        let _ = ui_chan.send(ev);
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
                    let _ = ui_chan.send(event_loop.UiEvent.CloseWindow());
                    ui_chan.close();
                    break;
                }
            }

            summary = ui_task.wait();
        }

        let _ = registered;
        rows_created = counters.created_count();
        rows_destroyed = counters.destroyed_count();
    }

    if exit_code != 0 {
        return exit_code;
    }
    if !summary.stale_ok { return 81; }
    if rows_created != rows_destroyed { return 82; }
    let started = summary.tasks_started;
    let finished = summary.tasks_finished;
    let cancelled = summary.tasks_cancelled;
    if started != finished { return 83; }
    if smoke_mode {
        if !saw_final_gen_batch_in_flight { return 84; }
        if !close_posted { return 85; }
        if cancelled <= pre_close_cancelled { return 86; }
        if started < 5 { return 87; }
        let _ = io.print("ZUI_WIN32_SMOKE_OK final_in_flight=1 cancelled=");
        let _ = io.print_i64(cancelled);
        let _ = io.print(" started=");
        let _ = io.print_i64(started);
        let _ = io.print(" finished=");
        let _ = io.print_i64(finished);
        let _ = io.print(" rows=");
        let _ = io.println_i64(rows_created);
    }
    return 0;
}
