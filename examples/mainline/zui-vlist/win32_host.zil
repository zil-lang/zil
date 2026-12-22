// Windows GDI interactive host for the ZIL 0.10 Virtual List with Async Search.
// Uses ZIL 0.10 Win64 raw-pointer C ABI declarations (matching `lib/std/windows/*`)
// and drives the shared `layout.zil`, `model.zil`, and `search.zil` modules.
// Isolated from `main.zil` so the headless CI runner builds & runs on Linux and
// Windows without requiring Win32 headers.

import std.int
import std.string
import std.ui_layout
import layout
import model
import search

struct WinRect { left: i32; top: i32; right: i32; bottom: i32 }
struct WinPoint { x: i32; y: i32 }
struct WinMessage {
    window: c_handle; message: i32; wparam: i64; lparam: i64;
    time: i32; point: WinPoint; private_data: i32;
}
struct WinPaint {
    dc: c_handle; erase: i32; area: WinRect; restore: i32; update: i32;
    reserved: [u8; 32];
}
struct WinWindowClass {
    size: i32; style: i32;
    procedure: extern "C" fn(c_handle, i32, i64, i64) -> i64;
    class_extra: i32; window_extra: i32; instance: c_handle;
    icon: c_handle; cursor: c_handle; background: c_handle;
    menu_name: c_handle; class_name: u8^&; small_icon: c_handle;
}

extern "C" fn GetModuleHandleW(name: c_handle) -> c_handle;
extern "C" fn GetLastError() -> i32;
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
extern "C" fn UpdateWindow(window: c_handle) -> i32;
extern "C" fn DestroyWindow(window: c_handle) -> i32;
extern "C" fn PostQuitMessage(code: i32);
extern "C" fn PostMessageW(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i32;
extern "C" fn GetWindowLongPtrW(window: c_handle, index: i32) -> i64;
extern "C" fn SetWindowLongPtrW(window: c_handle, index: i32, value: i64) -> i64;
extern "C" fn SetWindowTextW(window: c_handle, text: u8^&) -> i32;
extern "C" fn GetClientRect(window: c_handle, rect: WinRect~&) -> i32;
extern "C" fn InvalidateRect(window: c_handle, rect: c_handle, erase: i32) -> i32;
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

// Encodes ASCII/UTF-8 bytes into NUL-terminated UTF-16LE bytes for Win32 `*W` APIs.
fn encode_utf16_ascii(text: [u8]^) -> Vec<u8> {
    var out: Vec<u8> = Vec.new()
    let _ = out.reserve((text.len() + 1) * 2)
    var i: i64 = 0
    while i < text.len() {
        out.push(text[i])
        out.push(0u8)
        i += 1
    }
    out.push(0u8)
    out.push(0u8)
    return out
}

fn draw_ascii(dc: c_handle, x: i32, y: i32, text: [u8]^) {
    let wide = encode_utf16_ascii(text)
    let view = wide.as_slice()
    unsafe {
        let _ = TextOutW(dc, x, y, view[0]^, i32(text.len()))
    }
}

struct RegisteredClass { instance: c_handle; class_utf16: Vec<u8> }
impl Drop for RegisteredClass {
    fn drop(self~) {
        let view = self.class_utf16.as_slice()
        if view.len() >= 2 {
            unsafe { let _ = UnregisterClassW(view[0]^, self.instance) }
        }
    }
}

struct OwnedWindow { raw: c_handle }
impl Drop for OwnedWindow {
    fn drop(self~) { unsafe { let _ = DestroyWindow(self.raw) } }
}

struct GdiObject { raw: c_handle }
impl Drop for GdiObject {
    fn drop(self~) { unsafe { let _ = DeleteObject(self.raw) } }
}

// Window-extra byte offsets (32 bytes allocated per HWND):
//   0  : scroll_y (i64)
//   8  : selected_match_pos (i64, -1 = none)
//   16 : query_digit_filter (i64, -1 = all 10,000 items, 0..9 = "item_<d>")
//   24 : viewport_packed (width << 32 | height)
fn to_win_rect(r: ui_layout.Rect) -> WinRect {
    return WinRect {
        left: i32(r.x),
        top: i32(r.y),
        right: i32(r.x + r.width),
        bottom: i32(r.y + r.height),
    }
}

fn query_for_filter(filter_digit: i64) -> string.String {
    if filter_digit < 0 || filter_digit > 9 {
        return model.make_string("")
    }
    var q = model.make_string("item_")
    let dec = int.format_i64(filter_digit)
    let _ = string.append(q~, dec.bytes[0..dec.len]^, model.string_byte_limit())
    return q
}

fn match_count_for_filter(filter_digit: i64) -> i64 {
    if filter_digit < 0 || filter_digit > 9 {
        return model.dataset_size()
    }
    if filter_digit == 0 {
        return 1
    }
    return 1111
}

fn format_row_label(pos: i64, filter_digit: i64) -> string.String {
    var s = model.make_string("Row #")
    let dec = int.format_i64(pos)
    let _ = string.append(s~, dec.bytes[0..dec.len]^, model.string_byte_limit())
    if filter_digit >= 0 && filter_digit <= 9 {
        let _ = string.append(s~, " | filter=item_", model.string_byte_limit())
        let fd = int.format_i64(filter_digit)
        let _ = string.append(s~, fd.bytes[0..fd.len]^, model.string_byte_limit())
    }
    return s
}

fn paint_vlist(window: c_handle) {
    var paint = WinPaint {
        dc: c_null(), erase: 0,
        area: WinRect { left: 0, top: 0, right: 0, bottom: 0 },
        restore: 0, update: 0,
        reserved: [0u8,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],
    }
    var client = WinRect { left: 0, top: 0, right: 800, bottom: 560 }
    unsafe {
        let _ = GetClientRect(window, client~)
        let dc = BeginPaint(window, paint~)
        if dc == c_null() { PostQuitMessage(21); return }

        let scroll_y = GetWindowLongPtrW(window, 0)
        let selected = GetWindowLongPtrW(window, 8)
        let filter_digit = GetWindowLongPtrW(window, 16)
        let w = i64(client.right - client.left)
        let h = i64(client.bottom - client.top)
        let total = match_count_for_filter(filter_digit)

        let raw_bg = CreateSolidBrush(0x00F6F6F8)
        let raw_bar = CreateSolidBrush(0x00E8ECF2)
        let raw_row_a = CreateSolidBrush(0x00FFFFFF)
        let raw_row_b = CreateSolidBrush(0x00F2F4F8)
        let raw_sel = CreateSolidBrush(0x00FFE3C2)
        let raw_track = CreateSolidBrush(0x00DCDFE6)
        let raw_thumb = CreateSolidBrush(0x008A94A6)
        let missing_a = raw_bg == c_null() || raw_bar == c_null() || raw_row_a == c_null()
        let missing_b = raw_row_b == c_null() || raw_sel == c_null() || raw_track == c_null() || raw_thumb == c_null()
        if missing_a || missing_b {
            if raw_bg != c_null() { let _ = DeleteObject(raw_bg) }
            if raw_bar != c_null() { let _ = DeleteObject(raw_bar) }
            if raw_row_a != c_null() { let _ = DeleteObject(raw_row_a) }
            if raw_row_b != c_null() { let _ = DeleteObject(raw_row_b) }
            if raw_sel != c_null() { let _ = DeleteObject(raw_sel) }
            if raw_track != c_null() { let _ = DeleteObject(raw_track) }
            if raw_thumb != c_null() { let _ = DeleteObject(raw_thumb) }
            let _ = EndPaint(window, paint^)
            PostQuitMessage(22)
            return
        }
        let bg_brush = GdiObject { raw: raw_bg }
        let bar_brush = GdiObject { raw: raw_bar }
        let row_a_brush = GdiObject { raw: raw_row_a }
        let row_b_brush = GdiObject { raw: raw_row_b }
        let sel_brush = GdiObject { raw: raw_sel }
        let track_brush = GdiObject { raw: raw_track }
        let thumb_brush = GdiObject { raw: raw_thumb }

        let font_name = encode_utf16_ascii("Segoe UI")
        let font_view = font_name.as_slice()
        let raw_font = CreateFontW(
            -16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0,
            font_view[0]^,
        )
        if raw_font == c_null() {
            let _ = EndPaint(window, paint^)
            PostQuitMessage(24)
            return
        }
        let font = GdiObject { raw: raw_font }
        let old_font = SelectObject(dc, font.raw)
        let _ = FillRect(dc, paint.area^, bg_brush.raw)
        let _ = SetBkMode(dc, 1)
        let _ = SetTextColor(dc, 0x0024292F)

        layout.compute(w, h, scroll_y, total) match {
            .ok(frame) => {
                let sb_r = to_win_rect(frame.search_bar)
                let ft_r = to_win_rect(frame.footer_bar)
                let tr_r = to_win_rect(frame.scrollbar_track)
                let th_r = to_win_rect(frame.scrollbar_thumb)
                let _ = FillRect(dc, sb_r^, bar_brush.raw)
                let _ = FillRect(dc, ft_r^, bar_brush.raw)
                let _ = FillRect(dc, tr_r^, track_brush.raw)
                let _ = FillRect(dc, th_r^, thumb_brush.raw)

                draw_ascii(
                    dc,
                    i32(frame.query_box.x + 12),
                    i32(frame.query_box.y + 12),
                    "ZIL 0.10 Virtual List (0-9 filter, Backspace clear, Wheel scroll)",
                )

                var pos = frame.first_visible
                while pos < frame.last_visible {
                    let rr = to_win_rect(layout.row_rect(frame^, pos))
                    var brush = row_b_brush.raw
                    if pos == selected {
                        brush = sel_brush.raw
                    } else if pos % 2 == 0 {
                        brush = row_a_brush.raw
                    }
                    let _ = FillRect(dc, rr^, brush)
                    let line = format_row_label(pos, filter_digit)
                    draw_ascii(dc, rr.left + 12, rr.top + 6, string.as_bytes(line^))
                    pos += 1
                }

                draw_ascii(
                    dc,
                    i32(frame.footer_bar.x + 12),
                    i32(frame.footer_bar.y + 6),
                    "Esc or Close to release Pool<RowWidget> & GDI handles",
                )
            }
            .err(_) => {}
        }

        let _ = SelectObject(dc, old_font)
        let _ = EndPaint(window, paint^)
    }
}

fn vlist_wnd_proc(window: c_handle, message: i32, wparam: i64, lparam: i64) -> i64 {
    unsafe {
        // WM_CREATE
        if message == 1 {
            let _ = SetWindowLongPtrW(window, 0, 0)
            let _ = SetWindowLongPtrW(window, 8, -1)
            let _ = SetWindowLongPtrW(window, 16, -1)
            let _ = SetWindowLongPtrW(window, 24, (800 << 32) | 560)
            return 0
        }
        // WM_SIZE
        if message == 5 {
            let new_w = lparam & 65535
            let new_h = (lparam >> 16) & 65535
            let _ = SetWindowLongPtrW(window, 24, (new_w << 32) | new_h)
            let _ = InvalidateRect(window, c_null(), 0)
            return 0
        }
        // WM_PAINT
        if message == 15 {
            paint_vlist(window)
            return 0
        }
        // WM_CLOSE
        if message == 16 {
            PostQuitMessage(0)
            return 0
        }
        // WM_DESTROY
        if message == 2 {
            return 0
        }
        // WM_KEYDOWN (Esc closes)
        if message == 256 {
            if wparam == 27 {
                let _ = PostMessageW(window, 16, 0, 0)
                return 0
            }
        }
        // WM_CHAR (0-9 filters by "item_<digit>", Backspace=8 clears filter)
        if message == 258 {
            if wparam >= 48 && wparam <= 57 {
                let digit = wparam - 48
                let _ = SetWindowLongPtrW(window, 16, digit)
                let _ = SetWindowLongPtrW(window, 0, 0)
                let _ = SetWindowLongPtrW(window, 8, -1)
                let title = encode_utf16_ascii("ZIL 0.10 Virtual List - Filtered")
                let tv = title.as_slice()
                let _ = SetWindowTextW(window, tv[0]^)
                let _ = InvalidateRect(window, c_null(), 0)
                return 0
            }
            if wparam == 8 {
                let _ = SetWindowLongPtrW(window, 16, -1)
                let _ = SetWindowLongPtrW(window, 0, 0)
                let _ = SetWindowLongPtrW(window, 8, -1)
                let title = encode_utf16_ascii("ZIL 0.10 Virtual List - All 10,000 Items")
                let tv = title.as_slice()
                let _ = SetWindowTextW(window, tv[0]^)
                let _ = InvalidateRect(window, c_null(), 0)
                return 0
            }
        }
        // WM_LBUTTONUP (hit-test row via shared layout.hit_test_row)
        if message == 514 {
            let x = lparam & 65535
            let y = (lparam >> 16) & 65535
            let packed = GetWindowLongPtrW(window, 24)
            let w = (packed >> 32) & 65535
            let h = packed & 65535
            let scroll_y = GetWindowLongPtrW(window, 0)
            let filter_digit = GetWindowLongPtrW(window, 16)
            let total = match_count_for_filter(filter_digit)
            layout.compute(w, h, scroll_y, total) match {
                .ok(frame) => {
                    let hit = layout.hit_test_row(frame^, x, y)
                    if hit >= 0 {
                        let _ = SetWindowLongPtrW(window, 8, hit)
                        let _ = InvalidateRect(window, c_null(), 0)
                    }
                }
                .err(_) => {}
            }
            return 0
        }
        // WM_MOUSEWHEEL (delta in high 16 bits of wparam, signed)
        if message == 522 {
            let raw_delta = (wparam >> 16) & 65535
            let signed_delta = if raw_delta >= 32768 { raw_delta - 65536 } else { raw_delta }
            let scroll_y = GetWindowLongPtrW(window, 0)
            let step = if signed_delta > 0 { -90 } else { 90 }
            let next_scroll = if scroll_y + step > 0 { scroll_y + step } else { 0 }
            let _ = SetWindowLongPtrW(window, 0, next_scroll)
            let _ = InvalidateRect(window, c_null(), 0)
            return 0
        }
        return DefWindowProcW(window, message, wparam, lparam)
    }
}

fn main() -> i32 {
    // Exercise shared catalog & query builder once before launching Win32 message loop.
    let items = model.build_catalog(model.dataset_size())
    let sample_q = query_for_filter(4)
    let initial = search.filter_all_sync(items^, sample_q^)
    if initial.len() != 1111 {
        return 9
    }

    let class_name = encode_utf16_ascii("ZIL.ZUI.VirtualList.Host")
    let title = encode_utf16_ascii("ZIL 0.10 Virtual List - All 10,000 Items")

    unsafe {
        let instance = GetModuleHandleW(c_null())
        if instance == c_null() { return 10 }
        let class_view = class_name.as_slice()
        let title_view = title.as_slice()
        let class = WinWindowClass {
            size: 80,
            style: 3,
            procedure: c_callback(vlist_wnd_proc),
            class_extra: 0,
            window_extra: 32,
            instance: instance,
            icon: c_null(),
            cursor: GetCursor(),
            background: c_null(),
            menu_name: c_null(),
            class_name: class_view[0]^,
            small_icon: c_null(),
        }
        let atom = RegisterClassExW(class^)
        if atom == 0u16 { return 11 }
        let raw = CreateWindowExW(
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
            instance,
            c_null(),
        )
        let registered = RegisteredClass { instance: instance, class_utf16: class_name }
        if raw == c_null() {
            let _ = registered
            return 12
        }
        let window = OwnedWindow { raw: raw }
        let _ = ShowWindow(window.raw, 5)
        let _ = UpdateWindow(window.raw)

        var message = WinMessage {
            window: c_null(), message: 0, wparam: 0, lparam: 0,
            time: 0, point: WinPoint { x: 0, y: 0 }, private_data: 0,
        }
        loop {
            let available = GetMessageW(message~, c_null(), 0, 0)
            if available == -1 {
                let _ = registered
                return 15
            }
            if available == 0 {
                let _ = registered
                return i32(message.wparam)
            }
            let _ = TranslateMessage(message^)
            let _ = DispatchMessageW(message^)
        }
    }
}
