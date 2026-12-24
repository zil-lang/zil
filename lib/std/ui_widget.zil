// Scope-allocated ZUI widget protocol, lifecycle management, standard reusable
// widgets (`ButtonWidget`, `CheckboxWidget`, `TextInputWidget`, `ListViewWidget`),
// and `WidgetHost<@w>` coordinating `Vec<dyn UiWidget<@w>@w>`, `FocusManager`,
// and `PaintList` with zero heap allocation per widget or callback.

import std.int;
import std.string;
import std.ui_font as font;
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_scene as scene;
import std.utf8;

pub struct Size {
    pub width: i64,
    pub height: i64,
}

impl Size {
    pub fn new(width: i64, height: i64) -> Size {
        return Size { width: width, height: height };
    }
}

pub struct WidgetLifecycle {
    pub mounted: i64,
    pub unmounted: i64,
}

impl WidgetLifecycle {
    pub fn new() -> WidgetLifecycle {
        return WidgetLifecycle { mounted: 0, unmounted: 0 };
    }

    pub fn record_mount(self~) {
        self.mounted += 1;
    }

    pub fn record_unmount(self~) {
        self.unmounted += 1;
    }

    pub fn live(self^) -> i64 {
        return self.mounted - self.unmounted;
    }

    pub fn is_balanced(self^) -> bool {
        return self.mounted == self.unmounted;
    }
}

pub struct EventOutcome<@w> {
    pub handled: bool,
    pub needs_repaint: bool,
    pub request_focus: bool,
    pub deferred_callback: Option<(dyn Fn^() -> ())@w>,
}

impl<@w> EventOutcome<@w> {
    pub fn ignored() -> EventOutcome<@w> {
        return EventOutcome {
            handled: false,
            needs_repaint: false,
            request_focus: false,
            deferred_callback: Option.None(),
        };
    }

    pub fn handled_only(needs_repaint: bool, request_focus: bool) -> EventOutcome<@w> {
        return EventOutcome {
            handled: true,
            needs_repaint: needs_repaint,
            request_focus: request_focus,
            deferred_callback: Option.None(),
        };
    }

    pub fn with_callback(
        needs_repaint: bool,
        request_focus: bool,
        cb: Option<(dyn Fn^() -> ())@w>,
    ) -> EventOutcome<@w> {
        return EventOutcome {
            handled: true,
            needs_repaint: needs_repaint,
            request_focus: request_focus,
            deferred_callback: cb,
        };
    }

    pub fn run_callback(self) -> bool {
        self.deferred_callback match {
            Option.Some(cb) => {
                cb();
                return true;
            }
            Option.None() => {
                return false;
            }
        };
    }
}

pub trait UiWidget<@w> {
    fn widget_id(self^) -> i64 with sync;
    fn bounds(self^) -> layout.Rect with sync;
    fn is_focusable(self^) -> bool with sync;
    fn is_mounted(self^) -> bool with sync;
    fn set_focused(self~, focused: bool) with sync;
    fn mount(self~) -> bool with sync;
    fn unmount(self~) -> bool with sync;
    fn measure(self^, available: Size) -> Size with sync;
    fn layout(self~, bounds: layout.Rect) with sync;
    fn paint(self^, list: raster.PaintList~, focused: bool) with sync;
    fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync;
}

pub fn measure_widget<@w>(widget: #UiWidget<@w>^, available: Size) -> Size with sync {
    return widget.measure(available);
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo { return lo; }
    if value > hi { return hi; }
    return value;
}

fn make_string_or_empty(bytes: [u8]^, limit: i64) -> string.String {
    string.from_utf8(bytes, limit) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

fn inset_or_self(rect: layout.Rect, insets: layout.Insets) -> layout.Rect {
    rect.inset(insets) match {
        .ok(r) => { return r; }
        .err(_) => { return rect; }
    };
}

// ---------------------------------------------------------------------------
// ButtonWidget<@w>
// ---------------------------------------------------------------------------

pub struct ButtonWidget<@w> {
    pub id: i64,
    pub label: string.String,
    pub bounds: layout.Rect,
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub mounted: bool,
    pub clicks: i64,
    pub on_click: Option<(dyn Fn^() -> ())@w>,
}

impl<@w> ButtonWidget<@w> {
    pub fn new(id: i64, label: [u8]^) -> ButtonWidget<@w> {
        return ButtonWidget {
            id: id,
            label: make_string_or_empty(label, 512),
            bounds: layout.Rect.empty(),
            hovered: false,
            pressed: false,
            focused: false,
            mounted: false,
            clicks: 0,
            on_click: Option.None(),
        };
    }

    pub fn with_callback(
        id: i64,
        label: [u8]^,
        on_click: (dyn Fn^() -> ())@w,
    ) -> ButtonWidget<@w> {
        return ButtonWidget {
            id: id,
            label: make_string_or_empty(label, 512),
            bounds: layout.Rect.empty(),
            hovered: false,
            pressed: false,
            focused: false,
            mounted: false,
            clicks: 0,
            on_click: Option.Some(on_click),
        };
    }
}

impl<@w> UiWidget<@w> for ButtonWidget<@w> {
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
        self.hovered = false;
        self.pressed = false;
        self.focused = false;
        return true;
    }

    fn measure(self^, available: Size) -> Size with sync {
        let text_w = string.byte_len(self.label^) * 6 + 24;
        let raw_w = if text_w > 80 { text_w } else { 80 };
        let w = if available.width > 0 && raw_w > available.width { available.width } else { raw_w };
        let h = if available.height > 0 && 32 > available.height { available.height } else { 32 };
        return Size { width: w, height: h };
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
    }

    fn paint(self^, list: raster.PaintList~, focused: bool) with sync {
        var bg = raster.Color.rgb(52u8, 84u8, 138u8);
        if self.pressed {
            bg = raster.Color.rgb(34u8, 58u8, 102u8);
        } else if self.hovered {
            bg = raster.Color.rgb(72u8, 108u8, 168u8);
        }
        let border = raster.Color.rgb(28u8, 44u8, 76u8);
        let fg = raster.Color.rgb(245u8, 248u8, 255u8);
        list.fill_rect(self.bounds, bg, false);
        list.stroke_rect(self.bounds, border, 1, false);
        let inner = inset_or_self(self.bounds, layout.Insets.symmetric(8, 6));
        list.draw_text_bytes(inner, string.as_bytes(self.label^), fg);
        if focused || self.focused {
            list.focus_ring(self.bounds, raster.Color.rgb(255u8, 200u8, 40u8), 2);
        }
    }

    fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerMove(x, y) => {
                let next_hover = self.bounds.contains(x, y);
                let changed = next_hover != self.hovered;
                self.hovered = next_hover;
                if changed {
                    return EventOutcome {
                        handled: false,
                        needs_repaint: true,
                        request_focus: false,
                        deferred_callback: Option.None(),
                    };
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.hovered = true;
                    self.pressed = true;
                    return EventOutcome.handled_only(true, true);
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.PointerUp(x, y, button) => {
                if button == 0 && self.pressed {
                    self.pressed = false;
                    if self.bounds.contains(x, y) {
                        self.clicks += 1;
                        return EventOutcome.with_callback(true, true, self.on_click);
                    }
                    return EventOutcome.handled_only(true, false);
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.KeyDown(key, _) => {
                if !focused {
                    return EventOutcome.ignored();
                }
                key match {
                    input.KeyCode.Enter() => {
                        self.clicks += 1;
                        return EventOutcome.with_callback(true, false, self.on_click);
                    }
                    input.KeyCode.Space() => {
                        self.clicks += 1;
                        return EventOutcome.with_callback(true, false, self.on_click);
                    }
                    _ => {
                        return EventOutcome.ignored();
                    }
                };
            }
            _ => {
                return EventOutcome.ignored();
            }
        };
    }
}

// ---------------------------------------------------------------------------
// CheckboxWidget<@w>
// ---------------------------------------------------------------------------

pub struct CheckboxWidget<@w> {
    pub id: i64,
    pub label: string.String,
    pub bounds: layout.Rect,
    pub checked: bool,
    pub hovered: bool,
    pub focused: bool,
    pub mounted: bool,
    pub toggles: i64,
    pub on_toggle: Option<(dyn Fn^() -> ())@w>,
}

impl<@w> CheckboxWidget<@w> {
    pub fn new(id: i64, label: [u8]^, checked: bool) -> CheckboxWidget<@w> {
        return CheckboxWidget {
            id: id,
            label: make_string_or_empty(label, 512),
            bounds: layout.Rect.empty(),
            checked: checked,
            hovered: false,
            focused: false,
            mounted: false,
            toggles: 0,
            on_toggle: Option.None(),
        };
    }

    pub fn with_callback(
        id: i64,
        label: [u8]^,
        checked: bool,
        on_toggle: (dyn Fn^() -> ())@w,
    ) -> CheckboxWidget<@w> {
        return CheckboxWidget {
            id: id,
            label: make_string_or_empty(label, 512),
            bounds: layout.Rect.empty(),
            checked: checked,
            hovered: false,
            focused: false,
            mounted: false,
            toggles: 0,
            on_toggle: Option.Some(on_toggle),
        };
    }
}

impl<@w> UiWidget<@w> for CheckboxWidget<@w> {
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
        self.hovered = false;
        self.focused = false;
        return true;
    }

    fn measure(self^, available: Size) -> Size with sync {
        let text_w = 24 + string.byte_len(self.label^) * 6 + 12;
        let raw_w = if text_w > 80 { text_w } else { 80 };
        let w = if available.width > 0 && raw_w > available.width { available.width } else { raw_w };
        let h = if available.height > 0 && 24 > available.height { available.height } else { 24 };
        return Size { width: w, height: h };
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
    }

    fn paint(self^, list: raster.PaintList~, focused: bool) with sync {
        let box_size = if self.bounds.height >= 16 { 16 } else { self.bounds.height };
        let box_y = self.bounds.y + (self.bounds.height - box_size) / 2;
        let box_rect = layout.Rect {
            x: self.bounds.x + 4,
            y: box_y,
            width: box_size,
            height: box_size,
        };
        let bg = if self.hovered {
            raster.Color.rgb(235u8, 240u8, 248u8);
        } else {
            raster.Color.rgb(250u8, 250u8, 252u8);
        };
        list.fill_rect(box_rect, bg, false);
        list.stroke_rect(box_rect, raster.Color.rgb(60u8, 72u8, 92u8), 1, false);
        if self.checked {
            let check_rect = inset_or_self(box_rect, layout.Insets.all(3));
            list.fill_rect(check_rect, raster.Color.rgb(42u8, 128u8, 76u8), false);
        }
        let label_x = box_rect.x + box_rect.width + 6;
        let label_w = if self.bounds.right() > label_x { self.bounds.right() - label_x } else { 0 };
        let label_rect = layout.Rect {
            x: label_x,
            y: self.bounds.y + 4,
            width: label_w,
            height: if self.bounds.height > 8 { self.bounds.height - 8 } else { self.bounds.height },
        };
        list.draw_text_bytes(label_rect, string.as_bytes(self.label^), raster.Color.rgb(24u8, 28u8, 36u8));
        if focused || self.focused {
            list.focus_ring(self.bounds, raster.Color.rgb(255u8, 200u8, 40u8), 2);
        }
    }

    fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerMove(x, y) => {
                let next_hover = self.bounds.contains(x, y);
                let changed = next_hover != self.hovered;
                self.hovered = next_hover;
                if changed {
                    return EventOutcome {
                        handled: false,
                        needs_repaint: true,
                        request_focus: false,
                        deferred_callback: Option.None(),
                    };
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.checked = !self.checked;
                    self.toggles += 1;
                    return EventOutcome.with_callback(true, true, self.on_toggle);
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.KeyDown(key, _) => {
                if !focused {
                    return EventOutcome.ignored();
                }
                key match {
                    input.KeyCode.Space() => {
                        self.checked = !self.checked;
                        self.toggles += 1;
                        return EventOutcome.with_callback(true, false, self.on_toggle);
                    }
                    _ => {
                        return EventOutcome.ignored();
                    }
                };
            }
            _ => {
                return EventOutcome.ignored();
            }
        };
    }
}

// ---------------------------------------------------------------------------
// TextInputWidget<@w>
// ---------------------------------------------------------------------------

fn count_valid_utf8_bytes(src: [u8]^) -> i64 with sync {
    let n = src.len();
    if n <= 0 {
        return 0;
    }
    if utf8.is_valid(src) {
        return n;
    }
    var i: i64 = 0;
    var valid_len: i64 = 0;
    while i < n {
        let sc = utf8.decode(src, i);
        if sc.status == 1 && sc.next > i && sc.next <= n {
            valid_len += sc.next - i;
            i = sc.next;
        } else {
            i += 1;
        }
    }
    return valid_len;
}

pub struct TextInputWidget<@w> {
    pub id: i64,
    pub text: string.String,
    pub buffer: scene.Utf8TextBuffer,
    pub cursor: i64,
    pub byte_limit: i64,
    pub bounds: layout.Rect,
    pub focused: bool,
    pub mounted: bool,
    pub edits: i64,
}

impl<@w> TextInputWidget<@w> {
    pub fn new(id: i64, initial: [u8]^, byte_limit: i64) -> TextInputWidget<@w> {
        let limit = if byte_limit > 0 { byte_limit } else { 256 };
        let s = make_string_or_empty(initial, limit);
        let buf = scene.Utf8TextBuffer.from_bytes(string.as_bytes(s^));
        let cur = buf.len_chars();
        return TextInputWidget {
            id: id,
            text: s,
            buffer: buf,
            cursor: cur,
            byte_limit: limit,
            bounds: layout.Rect.empty(),
            focused: false,
            mounted: false,
            edits: 0,
        };
    }

    fn calc_cursor_scalar(self^) -> i64 with sync {
        let cb = self.buffer.cursor_byte();
        let bytes = self.buffer.as_bytes();
        if cb <= 0 {
            return 0;
        }
        return font.count_codepoints(bytes[0..cb]^);
    }

    fn sync_view(self~) with sync {
        let next_txt = make_string_or_empty(self.buffer.as_bytes(), self.byte_limit);
        let next_cur = self.calc_cursor_scalar();
        self.text = next_txt;
        self.cursor = next_cur;
    }

    pub fn text_bytes(self^) -> [u8]^ {
        return self.buffer.as_bytes();
    }

    pub fn cursor_pos(self^) -> i64 {
        return self.cursor;
    }

    pub fn text_len(self^) -> i64 {
        return self.buffer.len_chars();
    }

    pub fn len_chars(self^) -> i64 {
        return self.buffer.len_chars();
    }

    pub fn cursor_byte(self^) -> i64 {
        return self.buffer.cursor_byte();
    }

    pub fn has_selection(self^) -> bool {
        return self.buffer.has_selection();
    }

    pub fn insert_text(self~, s: [u8]^) -> bool with sync {
        let ins_bytes = count_valid_utf8_bytes(s);
        let cb = self.buffer.cursor_byte();
        let ab = self.buffer.anchor_byte();
        let sel_bytes = if cb >= ab { cb - ab } else { ab - cb };
        if ins_bytes == 0 && sel_bytes == 0 {
            return false;
        }
        if self.buffer.len_bytes() - sel_bytes + ins_bytes > self.byte_limit {
            return false;
        }
        self.buffer.insert_bytes(s);
        self.sync_view();
        self.edits += 1;
        return true;
    }

    pub fn backspace(self~) -> bool with sync {
        if !self.buffer.backspace() {
            return false;
        }
        self.sync_view();
        self.edits += 1;
        return true;
    }

    pub fn delete_forward(self~) -> bool with sync {
        if !self.buffer.delete_forward() {
            return false;
        }
        self.sync_view();
        self.edits += 1;
        return true;
    }

    pub fn move_left(self~, extend_selection: bool) -> bool with sync {
        let old_c = self.buffer.cursor_byte();
        let old_a = self.buffer.anchor_byte();
        self.buffer.move_left(extend_selection);
        let next_cur = self.calc_cursor_scalar();
        self.cursor = next_cur;
        return self.buffer.cursor_byte() != old_c || self.buffer.anchor_byte() != old_a;
    }

    pub fn move_right(self~, extend_selection: bool) -> bool with sync {
        let old_c = self.buffer.cursor_byte();
        let old_a = self.buffer.anchor_byte();
        self.buffer.move_right(extend_selection);
        let next_cur = self.calc_cursor_scalar();
        self.cursor = next_cur;
        return self.buffer.cursor_byte() != old_c || self.buffer.anchor_byte() != old_a;
    }

    pub fn move_home(self~, extend_selection: bool) with sync {
        self.buffer.move_home(extend_selection);
        let next_cur = self.calc_cursor_scalar();
        self.cursor = next_cur;
    }

    pub fn move_end(self~, extend_selection: bool) with sync {
        self.buffer.move_end(extend_selection);
        let next_cur = self.calc_cursor_scalar();
        self.cursor = next_cur;
    }

    pub fn select_all(self~) with sync {
        self.buffer.select_all();
        let next_cur = self.calc_cursor_scalar();
        self.cursor = next_cur;
    }

    pub fn clear_text(self~) with sync {
        self.buffer.clear();
        self.sync_view();
        self.edits += 1;
    }

    fn insert_ascii(self~, ch: u8) -> bool with sync {
        if ch < 32u8 || ch > 126u8 {
            return false;
        }
        let buf = [ch];
        return self.insert_text(buf[0..1]^);
    }
}

impl<@w> UiWidget<@w> for TextInputWidget<@w> {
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
        self.focused = false;
        return true;
    }

    fn measure(self^, available: Size) -> Size with sync {
        let w = if available.width > 0 && 200 > available.width { available.width } else { 200 };
        let h = if available.height > 0 && 30 > available.height { available.height } else { 30 };
        return Size { width: w, height: h };
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
    }

    fn paint(self^, list: raster.PaintList~, focused: bool) with sync {
        let is_foc = focused || self.focused;
        list.fill_rect(self.bounds, raster.Color.rgb(255u8, 255u8, 255u8), false);
        let border = if is_foc {
            raster.Color.rgb(44u8, 120u8, 224u8);
        } else {
            raster.Color.rgb(140u8, 150u8, 165u8);
        };
        list.stroke_rect(self.bounds, border, if is_foc { 2 } else { 1 }, false);
        let inner = inset_or_self(self.bounds, layout.Insets.symmetric(6, 5));
        list.push_clip(inner);
        if self.buffer.has_selection() && inner.height > 2 {
            let bytes = self.buffer.as_bytes();
            let cb = self.buffer.cursor_byte();
            let ab = self.buffer.anchor_byte();
            let lo_b = if cb <= ab { cb } else { ab };
            let hi_b = if cb <= ab { ab } else { cb };
            let lo_c = font.count_codepoints(bytes[0..lo_b]^);
            let hi_c = font.count_codepoints(bytes[0..hi_b]^);
            let sel_w = (hi_c - lo_c) * 6;
            if sel_w > 0 {
                let sel_rect = layout.Rect {
                    x: inner.x + lo_c * 6,
                    y: inner.y + 1,
                    width: sel_w,
                    height: inner.height - 2,
                };
                list.fill_rect(sel_rect, raster.Color.rgb(186u8, 214u8, 250u8), false);
            }
        }
        list.draw_text_bytes(inner, self.buffer.as_bytes(), raster.Color.rgb(20u8, 24u8, 32u8));
        if is_foc && inner.height > 2 {
            let caret_x = inner.x + self.cursor * 6;
            let caret = layout.Rect { x: caret_x, y: inner.y + 1, width: 1, height: inner.height - 2 };
            list.fill_rect(caret, raster.Color.rgb(44u8, 120u8, 224u8), false);
        }
        list.pop_clip();
        if is_foc {
            list.focus_ring(self.bounds, raster.Color.rgb(255u8, 200u8, 40u8), 2);
        }
    }

    fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.move_end(false);
                    return EventOutcome.handled_only(true, true);
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.KeyDown(key, mods) => {
                if !focused {
                    return EventOutcome.ignored();
                }
                key match {
                    input.KeyCode.Char(ch) => {
                        if self.insert_ascii(ch) {
                            return EventOutcome.handled_only(true, false);
                        }
                        return EventOutcome.ignored();
                    }
                    input.KeyCode.Space() => {
                        if self.insert_ascii(32u8) {
                            return EventOutcome.handled_only(true, false);
                        }
                        return EventOutcome.ignored();
                    }
                    input.KeyCode.Backspace() => {
                        if self.backspace() {
                            return EventOutcome.handled_only(true, false);
                        }
                        return EventOutcome.ignored();
                    }
                    input.KeyCode.ArrowLeft() => {
                        if self.move_left(mods.shift) {
                            return EventOutcome.handled_only(true, false);
                        }
                        return EventOutcome.ignored();
                    }
                    input.KeyCode.ArrowRight() => {
                        if self.move_right(mods.shift) {
                            return EventOutcome.handled_only(true, false);
                        }
                        return EventOutcome.ignored();
                    }
                    _ => {
                        return EventOutcome.ignored();
                    }
                };
            }
            _ => {
                return EventOutcome.ignored();
            }
        };
    }
}

// ---------------------------------------------------------------------------
// ListViewWidget<@w>
// ---------------------------------------------------------------------------

pub struct ListViewWidget<@w> {
    pub id: i64,
    pub total_items: i64,
    pub row_height: i64,
    pub scroll_y: i64,
    pub selected: i64,
    pub first_visible: i64,
    pub last_visible: i64,
    pub bounds: layout.Rect,
    pub focused: bool,
    pub mounted: bool,
    pub scroll_events: i64,
    pub bound_ids: Vec<i64>,
    pub bound_labels: Vec<string.String>,
}

impl<@w> ListViewWidget<@w> {
    pub fn new(id: i64, total_items: i64, row_height: i64) -> ListViewWidget<@w> {
        let safe_items = if total_items > 0 { total_items } else { 0 };
        let safe_rh = if row_height > 0 { row_height } else { 24 };
        return ListViewWidget {
            id: id,
            total_items: safe_items,
            row_height: safe_rh,
            scroll_y: 0,
            selected: -1,
            first_visible: 0,
            last_visible: 0,
            bounds: layout.Rect.empty(),
            focused: false,
            mounted: false,
            scroll_events: 0,
            bound_ids: Vec.new(),
            bound_labels: Vec.new(),
        };
    }

    pub fn bind_rows(self~, ids: Vec<i64>, labels: Vec<string.String>) {
        var next_ids = ids;
        var next_labels = labels;
        let count = if next_ids.len() < next_labels.len() { next_ids.len() } else { next_labels.len() };
        while next_ids.len() > count {
            let _ = next_ids.pop();
        }
        while next_labels.len() > count {
            let _ = next_labels.pop();
        }
        self.bound_ids = next_ids;
        self.bound_labels = next_labels;
        self.total_items = count;
        if self.selected >= count {
            self.selected = -1;
        }
        self.sync_window();
    }

    pub fn append_bound_rows(self~, ids: Vec<i64>, labels: Vec<string.String>) {
        var rem_ids = ids;
        var rem_labels = labels;
        let count = if rem_ids.len() < rem_labels.len() { rem_ids.len() } else { rem_labels.len() };
        if count <= 0 {
            return;
        }
        while rem_labels.len() > count {
            let _ = rem_labels.pop();
        }
        var rev_labels: Vec<string.String> = Vec.new();
        let _ = rev_labels.reserve(count);
        while rem_labels.len() > 0 {
            rem_labels.pop() match {
                Option.Some(s) => { rev_labels.push(s) }
                Option.None() => { break; }
            };
        }
        let next_id_cap = self.bound_ids.len() + count;
        let next_label_cap = self.bound_labels.len() + count;
        let _ = self.bound_ids.reserve(next_id_cap);
        let _ = self.bound_labels.reserve(next_label_cap);
        var i: i64 = 0;
        while i < count {
            let item_id: i64 = rem_ids.at(i).*;
            self.bound_ids.push(item_id);
            rev_labels.pop() match {
                Option.Some(s) => { self.bound_labels.push(s) }
                Option.None() => { break; }
            };
            i += 1;
        }
        let n_ids = self.bound_ids.len();
        let n_labels = self.bound_labels.len();
        self.total_items = if n_ids < n_labels { n_ids } else { n_labels };
        self.sync_window();
    }

    pub fn clear_bound_rows(self~) {
        self.bound_ids = Vec.new();
        self.bound_labels = Vec.new();
    }

    pub fn bound_row_count(self^) -> i64 {
        let n_ids = self.bound_ids.len();
        let n_labels = self.bound_labels.len();
        return if n_ids < n_labels { n_ids } else { n_labels };
    }

    pub fn row_item_id(self^, row_idx: i64) -> i64 {
        if row_idx < 0 || row_idx >= self.total_items {
            return -1;
        }
        if row_idx < self.bound_ids.len() {
            return self.bound_ids.at(row_idx).*;
        }
        return row_idx;
    }

    pub fn row_label_bytes<@a>(self^a, row_idx: i64) -> Option<[u8]^a> {
        if row_idx >= 0 && row_idx < self.bound_labels.len() {
            return Option.<[u8]^a>.Some(string.as_bytes(self.bound_labels.at(row_idx)));
        }
        return Option.<[u8]^a>.None();
    }

    pub fn row_label<@a>(self^a, row_idx: i64) -> Option<string.Str<@a>> {
        if row_idx >= 0 && row_idx < self.bound_labels.len() {
            return Option.<string.Str<@a>>.Some(string.as_str(self.bound_labels.at(row_idx)));
        }
        return Option.<string.Str<@a>>.None();
    }

    pub fn selected_item_id(self^) -> i64 {
        if self.selected < 0 || self.selected >= self.total_items {
            return -1;
        }
        return self.row_item_id(self.selected);
    }

    pub fn visible_window(self^) -> (i64, i64) {
        return (self.first_visible, self.last_visible);
    }

    pub fn visible_count(self^) -> i64 {
        return self.last_visible - self.first_visible;
    }

    pub fn selected_index(self^) -> i64 {
        return self.selected;
    }

    pub fn scroll_offset(self^) -> i64 {
        return self.scroll_y;
    }

    fn content_height(self^) -> i64 {
        return self.total_items * self.row_height;
    }

    fn sync_window(self~) {
        layout.ScrollViewport.new(self.bounds, self.content_height(), self.scroll_y) match {
            .ok(vp) => {
                self.scroll_y = vp.scroll_y;
                let (first, last) = vp.visible_range(self.row_height, self.total_items);
                self.first_visible = first;
                self.last_visible = last;
            }
            .err(_) => {
                self.scroll_y = 0;
                self.first_visible = 0;
                self.last_visible = 0;
            }
        };
    }

    fn ensure_selected_visible(self~) {
        if self.selected < 0 || self.bounds.height <= 0 {
            return;
        }
        let row_top = self.selected * self.row_height;
        let row_bottom = row_top + self.row_height;
        if row_top < self.scroll_y {
            self.scroll_y = row_top;
        } else if row_bottom > self.scroll_y + self.bounds.height {
            self.scroll_y = row_bottom - self.bounds.height;
        }
        self.sync_window();
    }
}

impl<@w> UiWidget<@w> for ListViewWidget<@w> {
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
        self.focused = false;
        return true;
    }

    fn measure(self^, available: Size) -> Size with sync {
        let desired_h = clamp_i64(self.content_height(), self.row_height, 240);
        let w = if available.width > 0 && 240 > available.width { available.width } else { 240 };
        let h = if available.height > 0 && desired_h > available.height { available.height } else { desired_h };
        return Size { width: w, height: h };
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
        self.sync_window();
    }

    fn paint(self^, list: raster.PaintList~, focused: bool) with sync {
        list.fill_rect(self.bounds, raster.Color.rgb(246u8, 248u8, 252u8), false);
        list.stroke_rect(self.bounds, raster.Color.rgb(130u8, 140u8, 155u8), 1, false);
        if self.bounds.width <= 0 || self.bounds.height <= 0 {
            return;
        }
        list.push_clip(self.bounds);
        let bar_w = if self.bounds.width > 18 { 10 } else { 0 };
        let content_w = self.bounds.width - bar_w;
        var row = self.first_visible;
        while row < self.last_visible {
            let row_y = self.bounds.y + row * self.row_height - self.scroll_y;
            let row_rect = layout.Rect {
                x: self.bounds.x,
                y: row_y,
                width: content_w,
                height: self.row_height,
            };
            var row_bg = raster.Color.rgb(240u8, 244u8, 250u8);
            if row == self.selected {
                row_bg = raster.Color.rgb(208u8, 228u8, 255u8);
            } else if row % 2 == 0 {
                row_bg = raster.Color.rgb(255u8, 255u8, 255u8);
            }
            list.fill_rect(row_rect, row_bg, false);
            let text_rect = inset_or_self(row_rect, layout.Insets.symmetric(6, 4));
            let text_color = raster.Color.rgb(24u8, 28u8, 36u8);
            if self.bound_labels.len() > 0 && row >= 0 && row < self.bound_labels.len() {
                list.draw_text_bytes(text_rect, string.as_bytes(self.bound_labels.at(row)), text_color);
            } else {
                var label = make_string_or_empty("row_", 64);
                let dec = int.format_i64(row);
                let _ = string.append(label~, dec.bytes[0..dec.len]^, 64);
                list.draw_text(text_rect, label, text_color);
            }
            row += 1;
        }
        if bar_w > 0 {
            let track = layout.Rect {
                x: self.bounds.x + content_w,
                y: self.bounds.y,
                width: bar_w,
                height: self.bounds.height,
            };
            list.fill_rect(track, raster.Color.rgb(225u8, 230u8, 238u8), false);
            layout.compute_scrollbar_thumb(track, self.bounds.height, self.content_height(), self.scroll_y, 16) match {
                .ok(thumb) => {
                    list.fill_rect(thumb, raster.Color.rgb(120u8, 134u8, 154u8), false);
                }
                .err(_) => {}
            };
        }
        list.pop_clip();
        if focused || self.focused {
            list.focus_ring(self.bounds, raster.Color.rgb(255u8, 200u8, 40u8), 2);
        }
    }

    fn handle_event(self~, event: input.InputEvent, focused: bool) -> EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    if self.total_items > 0 {
                        let rel_y = (y - self.bounds.y) + self.scroll_y;
                        if rel_y >= 0 {
                            let idx = rel_y / self.row_height;
                            if idx >= 0 && idx < self.total_items {
                                self.selected = idx;
                            }
                        }
                    }
                    return EventOutcome.handled_only(true, true);
                }
                return EventOutcome.ignored();
            }
            input.InputEvent.Wheel(x, y, delta_y) => {
                if !self.bounds.contains(x, y) && !focused {
                    return EventOutcome.ignored();
                }
                self.scroll_y += delta_y;
                self.scroll_events += 1;
                self.sync_window();
                return EventOutcome.handled_only(true, false);
            }
            input.InputEvent.KeyDown(key, _) => {
                if !focused || self.total_items <= 0 {
                    return EventOutcome.ignored();
                }
                key match {
                    input.KeyCode.ArrowDown() => {
                        if self.selected < 0 {
                            self.selected = 0;
                        } else if self.selected < self.total_items - 1 {
                            self.selected += 1;
                        }
                        self.ensure_selected_visible();
                        return EventOutcome.handled_only(true, false);
                    }
                    input.KeyCode.ArrowUp() => {
                        if self.selected < 0 {
                            self.selected = 0;
                        } else if self.selected > 0 {
                            self.selected -= 1;
                        }
                        self.ensure_selected_visible();
                        return EventOutcome.handled_only(true, false);
                    }
                    _ => {
                        return EventOutcome.ignored();
                    }
                };
            }
            _ => {
                return EventOutcome.ignored();
            }
        };
    }
}

// ---------------------------------------------------------------------------
// WidgetHost<@w>
// ---------------------------------------------------------------------------

fn offscreen_coord() -> i64 with sync {
    return -2147483649;
}

fn rect_eq(a: layout.Rect, b: layout.Rect) -> bool with sync {
    return a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height;
}

pub struct MountedWidgetMeta {
    pub clip: layout.Rect,
    pub has_custom_clip: bool,
    pub has_container_clip: bool,
    pub z_order: i32,
    pub has_custom_z: bool,
    pub enabled: bool,
}

pub struct WidgetHost<@w> {
    pub widgets: Vec<dyn UiWidget<@w>@w>,
    pub widget_meta: Vec<MountedWidgetMeta>,
    pub focus: input.FocusManager,
    pub paint_list: raster.PaintList,
    pub hit_regions: Vec<input.HitRegion>,
    pub lifecycle: WidgetLifecycle,
    pub hovered_id: i64,
    pub captured_id: i64,
    pub needs_repaint: bool,
    pub z_cache: scene.ZOrderCache,
    pub dirty: scene.DirtyTracker,
    pub next_default_z: i64,
    paint_order_indices: Vec<i64>,
    paint_order_dirty: bool,
}

impl<@w> WidgetHost<@w> {
    pub fn new() -> WidgetHost<@w> {
        return WidgetHost {
            widgets: Vec.new(),
            widget_meta: Vec.new(),
            focus: input.FocusManager.new(),
            paint_list: raster.PaintList.new(),
            hit_regions: Vec.new(),
            lifecycle: WidgetLifecycle.new(),
            hovered_id: -1,
            captured_id: -1,
            needs_repaint: true,
            z_cache: scene.ZOrderCache.new(),
            dirty: scene.DirtyTracker.new(),
            next_default_z: 0,
            paint_order_indices: Vec.new(),
            paint_order_dirty: false,
        };
    }

    pub fn widget_count(self^) -> i64 {
        return self.widgets.len();
    }

    pub fn paint_sort_runs(self^) -> i64 {
        return self.z_cache.sort_runs();
    }

    pub fn mark_dirty(self~, r: layout.Rect) {
        self.dirty.mark_dirty(r);
        if self.dirty.is_dirty() {
            self.needs_repaint = true;
        }
    }

    pub fn mark_all_dirty(self~, width: i64, height: i64) {
        self.dirty.mark_full(width, height);
        if self.dirty.is_dirty() {
            self.needs_repaint = true;
        }
    }

    pub fn has_dirty(self^) -> bool {
        return self.dirty.is_dirty();
    }

    fn ensure_paint_order(self~) with sync {
        let count = self.widgets.len();
        if !self.paint_order_dirty && !self.z_cache.is_dirty() && self.paint_order_indices.len() == count {
            return;
        }
        self.z_cache.ensure_sorted();
        self.paint_order_indices.truncate(0);
        if count > 0 {
            let _ = self.paint_order_indices.reserve(count);
            var i: i64 = 0;
            while i < count {
                self.paint_order_indices.push(i);
                i += 1;
            }
            // In-place Knuth-gap shell sort on direct slot indices ordered by
            // ascending (z_order, slot_index), matching ZOrderCache (z_order, mount_index)
            // with zero find_widget_index lookups on steady-state frames.
            var gap: i64 = 1;
            while gap < count / 3 {
                gap = gap * 3 + 1;
            }
            while gap >= 1 {
                var pos = gap;
                while pos < count {
                    let key_idx = self.paint_order_indices.at(pos).*;
                    let key_z = self.widget_meta.at(key_idx).*.z_order;
                    var j = pos;
                    while j >= gap {
                        let prev_idx = self.paint_order_indices.at(j - gap).*;
                        let prev_z = self.widget_meta.at(prev_idx).*.z_order;
                        if key_z < prev_z || (key_z == prev_z && key_idx < prev_idx) {
                            self.paint_order_indices.at_mut(j).* = prev_idx;
                            j -= gap;
                        } else {
                            break;
                        }
                    }
                    self.paint_order_indices.at_mut(j).* = key_idx;
                    pos += 1;
                }
                gap = gap / 3;
            }
        }
        self.paint_order_dirty = false;
    }

    fn mark_widget_dirty(self~, idx: i64) with sync {
        if idx < 0 || idx >= self.widgets.len() {
            return;
        }
        let eff = self.effective_widget_clip(idx);
        if !eff.is_empty() {
            self.dirty.mark_dirty(eff);
        } else {
            let b = self.widgets.at(idx).*.bounds();
            self.dirty.mark_dirty(b);
        }
    }

    fn mark_widget_id_dirty(self~, widget_id: i64) with sync {
        if widget_id < 0 {
            return;
        }
        let idx = self.find_widget_index(widget_id);
        if idx >= 0 {
            self.mark_widget_dirty(idx);
        }
    }

    fn mark_focus_transition_dirty(self~, prev_focus: Option<i64>) with sync {
        let next_focus = self.focus.focused_id();
        let prev_id = prev_focus match {
            Option.Some(id) => id,
            Option.None() => -1,
        };
        let next_id = next_focus match {
            Option.Some(id) => id,
            Option.None() => -1,
        };
        if prev_id != next_id {
            if prev_id >= 0 {
                self.mark_widget_id_dirty(prev_id);
            }
            if next_id >= 0 {
                self.mark_widget_id_dirty(next_id);
            }
            self.needs_repaint = true;
        }
    }

    // Mounts a scope-allocated widget into the host.
    // Widget IDs must be non-negative (`widget_id() >= 0`); negative sentinel
    // values are reserved for hover/capture tracking and are rejected before
    // calling `widget.mount()` without mutating host state.
    pub fn mount_widget(self~, widget: dyn UiWidget<@w>@w) -> bool {
        let wid = widget.widget_id();
        if wid < 0 {
            return false;
        }
        if self.find_widget_index(wid) >= 0 {
            return false;
        }
        let did_mount = widget.mount();
        if !did_mount {
            return false;
        }
        self.lifecycle.record_mount();
        let b = widget.bounds();
        let raw_z = self.next_default_z;
        self.next_default_z += 1;
        let z = if raw_z > 2147483647 { 2147483647 } else { i32(raw_z) };
        self.widgets.push(widget);
        self.widget_meta.push(MountedWidgetMeta {
            clip: b,
            has_custom_clip: false,
            has_container_clip: false,
            z_order: z,
            has_custom_z: false,
            enabled: true,
        });
        self.hit_regions.push(input.HitRegion.new(wid, b, b, z));
        let _ = self.z_cache.register(wid, i64(z));
        self.paint_order_dirty = true;
        let new_idx = self.widgets.len() - 1;
        if widget.is_focusable() && self.is_widget_enabled(new_idx) {
            let _ = self.focus.register(wid);
        }
        self.dirty.mark_dirty(b);
        self.needs_repaint = true;
        return true;
    }

    pub fn set_widget_clip(self~, widget_id: i64, clip: layout.Rect) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        let old_eff = self.effective_widget_clip(idx);
        var m = self.widget_meta.at(idx).*;
        m.clip = clip;
        m.has_custom_clip = true;
        self.widget_meta.at_mut(idx).* = m;
        self.rebuild_hit_regions();
        self.dirty.mark_dirty(old_eff);
        self.mark_widget_dirty(idx);
        self.needs_repaint = true;
        return true;
    }

    pub fn clear_widget_clip(self~, widget_id: i64) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        let old_eff = self.effective_widget_clip(idx);
        let b = self.widgets.at(idx).*.bounds();
        var m = self.widget_meta.at(idx).*;
        m.has_custom_clip = false;
        m.has_container_clip = false;
        m.clip = b;
        self.widget_meta.at_mut(idx).* = m;
        self.rebuild_hit_regions();
        self.dirty.mark_dirty(old_eff);
        self.dirty.mark_dirty(b);
        self.needs_repaint = true;
        return true;
    }

    pub fn set_widget_enabled(self~, widget_id: i64, enabled: bool) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        var m = self.widget_meta.at(idx).*;
        let was_enabled = m.enabled;
        m.enabled = enabled;
        self.widget_meta.at_mut(idx).* = m;
        if !enabled {
            let w = self.widgets.at(idx).*;
            let is_foc = self.focus.is_focused(widget_id);
            if self.hovered_id == widget_id {
                let _ = w.handle_event(
                    input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                    is_foc,
                );
                self.hovered_id = -1;
            }
            if self.captured_id == widget_id {
                let _ = w.handle_event(
                    input.InputEvent.PointerUp(offscreen_coord(), offscreen_coord(), 0),
                    is_foc,
                );
                self.captured_id = -1;
            }
        }
        self.rebuild_hit_regions();
        let prev_focus = self.focus.focused_id();
        if !enabled {
            let _ = self.focus.unregister(widget_id);
            self.sync_focus_flags();
        } else if !was_enabled {
            self.rebuild_focus_order();
        }
        self.mark_focus_transition_dirty(prev_focus);
        self.mark_widget_dirty(idx);
        self.needs_repaint = true;
        return true;
    }

    pub fn set_widget_z_index(self~, widget_id: i64, z_index: i32) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        var m = self.widget_meta.at(idx).*;
        let z_changed = m.z_order != z_index;
        m.z_order = z_index;
        m.has_custom_z = true;
        self.widget_meta.at_mut(idx).* = m;
        let _ = self.z_cache.set_z_order(widget_id, i64(z_index));
        if z_changed {
            self.paint_order_dirty = true;
        }
        self.rebuild_hit_regions();
        self.mark_widget_dirty(idx);
        self.needs_repaint = true;
        return true;
    }

    pub fn set_widget_bounds(self~, widget_id: i64, bounds: layout.Rect) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        let w = self.widgets.at(idx).*;
        let old_bounds = w.bounds();
        let old_eff = self.effective_widget_clip(idx);
        w.layout(bounds);
        self.rebuild_hit_regions();
        self.dirty.mark_dirty(old_bounds);
        self.dirty.mark_dirty(old_eff);
        self.dirty.mark_dirty(bounds);
        self.mark_widget_dirty(idx);
        self.needs_repaint = true;
        return true;
    }

    pub fn sync_hit_regions(self~) {
        self.sync_meta_from_hit_regions();
        self.rebuild_hit_regions();
    }

    pub fn unmount_widget(self~, widget_id: i64) -> bool {
        self.sync_meta_from_hit_regions();
        let idx = self.find_widget_index(widget_id);
        if idx < 0 {
            return false;
        }
        let target = self.widgets.at(idx).*;
        let old_bounds = target.bounds();
        let old_eff = self.effective_widget_clip(idx);
        if target.unmount() {
            self.lifecycle.record_unmount();
        }
        let prev_focus = self.focus.focused_id();
        let _ = self.focus.unregister(widget_id);
        let _ = self.z_cache.unregister(widget_id);
        self.paint_order_dirty = true;
        if self.hovered_id == widget_id {
            self.hovered_id = -1;
        }
        if self.captured_id == widget_id {
            self.captured_id = -1;
        }
        var old_widgets = replace(self.widgets, Vec.new());
        var old_meta = replace(self.widget_meta, Vec.new());
        var rev_widgets: Vec<dyn UiWidget<@w>@w> = Vec.new();
        var rev_meta: Vec<MountedWidgetMeta> = Vec.new();
        while old_widgets.len() > 0 {
            old_widgets.pop() match {
                Option.Some(w) => { rev_widgets.push(w) }
                Option.None() => { break; }
            };
            old_meta.pop() match {
                Option.Some(m) => { rev_meta.push(m) }
                Option.None() => { break; }
            };
        }
        var next_widgets: Vec<dyn UiWidget<@w>@w> = Vec.new();
        var next_meta: Vec<MountedWidgetMeta> = Vec.new();
        var i: i64 = 0;
        while rev_widgets.len() > 0 {
            rev_widgets.pop() match {
                Option.Some(w) => {
                    rev_meta.pop() match {
                        Option.Some(m) => {
                            if i != idx {
                                next_widgets.push(w);
                                next_meta.push(m);
                            }
                        }
                        Option.None() => { break; }
                    };
                }
                Option.None() => { break; }
            };
            i += 1;
        }
        self.widgets = next_widgets;
        self.widget_meta = next_meta;
        self.rebuild_hit_regions();
        self.sync_focus_flags();
        self.mark_focus_transition_dirty(prev_focus);
        self.dirty.mark_dirty(old_bounds);
        self.dirty.mark_dirty(old_eff);
        self.needs_repaint = true;
        return true;
    }

    pub fn unmount_all(self~) {
        var i: i64 = 0;
        let count = self.widgets.len();
        while i < count {
            let b = self.widgets.at(i).*.bounds();
            let eff = self.effective_widget_clip(i);
            self.dirty.mark_dirty(b);
            self.dirty.mark_dirty(eff);
            i += 1;
        }
        while self.widgets.len() > 0 {
            self.widgets.pop() match {
                Option.Some(w) => {
                    if w.unmount() {
                        self.lifecycle.record_unmount();
                    }
                }
                Option.None() => { break; }
            };
        }
        self.widget_meta.truncate(0);
        self.focus.clear();
        self.hit_regions.truncate(0);
        self.paint_list.clear();
        self.z_cache.clear();
        self.paint_order_indices.truncate(0);
        self.paint_order_dirty = false;
        self.hovered_id = -1;
        self.captured_id = -1;
        self.needs_repaint = self.dirty.is_dirty();
    }

    fn sync_meta_from_hit_regions(self~) with sync {
        let count = self.widgets.len();
        if self.hit_regions.len() != count || self.widget_meta.len() != count {
            return;
        }
        var enabled_changed = false;
        var i: i64 = 0;
        while i < count {
            let wid = self.widgets.at(i).*.widget_id();
            let reg = self.hit_regions.at(i).*;
            if reg.widget_id == wid {
                var m = self.widget_meta.at(i).*;
                var changed = false;
                let old_eff = self.effective_widget_clip(i);
                if reg.enabled != m.enabled {
                    m.enabled = reg.enabled;
                    changed = true;
                    enabled_changed = true;
                }
                if reg.z_order != m.z_order {
                    m.z_order = reg.z_order;
                    m.has_custom_z = true;
                    let _ = self.z_cache.set_z_order(wid, i64(reg.z_order));
                    self.paint_order_dirty = true;
                    changed = true;
                }
                if !rect_eq(reg.clip, m.clip) {
                    m.clip = reg.clip;
                    m.has_custom_clip = true;
                    changed = true;
                }
                if changed {
                    self.widget_meta.at_mut(i).* = m;
                    self.dirty.mark_dirty(old_eff);
                    self.mark_widget_dirty(i);
                    self.needs_repaint = true;
                }
            }
            i += 1;
        }
        if enabled_changed {
            self.rebuild_focus_order();
        }
    }

    fn rebuild_hit_regions(self~) with sync {
        var next: Vec<input.HitRegion> = Vec.new();
        let count = self.widgets.len();
        if count > 0 {
            let _ = next.reserve(count);
        }
        var i: i64 = 0;
        while i < count {
            let w = self.widgets.at(i).*;
            let wid = w.widget_id();
            let b = w.bounds();
            var m = self.widget_meta.at(i).*;
            var clip = b;
            if m.has_custom_clip || m.has_container_clip {
                clip = m.clip;
            } else {
                m.clip = b;
            }
            let z = m.z_order;
            self.widget_meta.at_mut(i).* = m;
            let _ = self.z_cache.set_z_order(wid, i64(z));
            next.push(input.HitRegion {
                widget_id: wid,
                bounds: b,
                clip: clip,
                z_order: z,
                enabled: m.enabled,
            });
            i += 1;
        }
        self.hit_regions = next;
    }

    fn rebuild_focus_order(self~) with sync {
        let prev_focused = self.focus.focused_id();
        self.focus.clear();
        var i: i64 = 0;
        while i < self.widgets.len() {
            let w = self.widgets.at(i).*;
            let enabled = if i < self.widget_meta.len() {
                self.widget_meta.at(i).*.enabled;
            } else {
                true;
            };
            if enabled && w.is_focusable() {
                let _ = self.focus.register(w.widget_id());
            }
            i += 1;
        }
        prev_focused match {
            Option.Some(fid) => {
                let idx = self.find_widget_index(fid);
                if idx >= 0 {
                    let enabled = if idx < self.widget_meta.len() {
                        self.widget_meta.at(idx).*.enabled;
                    } else {
                        true;
                    };
                    if enabled {
                        let _ = self.focus.set_focus(fid);
                    }
                }
            }
            Option.None() => {}
        };
        self.sync_focus_flags();
    }

    fn widget_z_order(self^, idx: i64) -> i32 with sync {
        if idx >= 0 && idx < self.widget_meta.len() {
            return self.widget_meta.at(idx).*.z_order;
        }
        return i32(idx);
    }

    fn effective_widget_clip(self^, idx: i64) -> layout.Rect with sync {
        if idx < 0 || idx >= self.widgets.len() {
            return layout.Rect.empty();
        }
        let b = self.widgets.at(idx).*.bounds();
        if idx < self.widget_meta.len() {
            let m = self.widget_meta.at(idx).*;
            if m.has_custom_clip || m.has_container_clip {
                return layout.intersect(b, m.clip) match {
                    .ok(r) => r,
                    .err(_) => layout.Rect.empty(),
                };
            }
        }
        return b;
    }

    fn sync_focus_flags(self~) with sync {
        var i: i64 = 0;
        while i < self.widgets.len() {
            let w = self.widgets.at(i).*;
            let wid = w.widget_id();
            let foc = self.focus.is_focused(wid);
            w.set_focused(foc);
            i += 1;
        }
    }

    fn find_widget_index(self^, widget_id: i64) -> i64 with sync {
        var i: i64 = 0;
        while i < self.widgets.len() {
            if self.widgets.at(i).*.widget_id() == widget_id {
                return i;
            }
            i += 1;
        }
        return -1;
    }

    fn is_widget_enabled(self^, idx: i64) -> bool with sync {
        if idx < 0 || idx >= self.widgets.len() {
            return false;
        }
        let wid = self.widgets.at(idx).*.widget_id();
        if idx < self.hit_regions.len() && self.hit_regions.at(idx).*.widget_id == wid {
            return self.hit_regions.at(idx).*.enabled;
        }
        if idx < self.widget_meta.len() {
            return self.widget_meta.at(idx).*.enabled;
        }
        return true;
    }

    fn is_point_inside_widget_hit_region(self^, idx: i64, x: i64, y: i64) -> bool with sync {
        if idx < 0 || idx >= self.widgets.len() {
            return false;
        }
        let wid = self.widgets.at(idx).*.widget_id();
        if idx < self.hit_regions.len() && self.hit_regions.at(idx).*.widget_id == wid {
            let reg = self.hit_regions.at(idx).*;
            if !reg.enabled {
                return false;
            }
            return layout.intersect(reg.bounds, reg.clip) match {
                .ok(effective) => layout.contains(effective, x, y),
                .err(_) => false,
            };
        }
        if idx < self.widget_meta.len() {
            let m = self.widget_meta.at(idx).*;
            if !m.enabled {
                return false;
            }
            let b = self.widgets.at(idx).*.bounds();
            let clip = if m.has_custom_clip || m.has_container_clip { m.clip } else { b };
            return layout.intersect(b, clip) match {
                .ok(effective) => layout.contains(effective, x, y),
                .err(_) => false,
            };
        }
        return false;
    }

    pub fn layout_stack(
        self~,
        bounds: layout.Rect,
        axis: layout.FlexAxis,
        gap: i64,
        cross_align: layout.Align,
    ) -> ()!layout.Error {
        self.sync_meta_from_hit_regions();
        let count = self.widgets.len();
        if count == 0 {
            self.hit_regions.truncate(0);
            return ();
        }
        let avail = Size { width: bounds.width, height: bounds.height };
        var items: Vec<layout.FlexItem> = Vec.new();
        var rects: Vec<layout.Rect> = Vec.new();
        if !items.reserve(count) || !rects.reserve(count) {
            return .err(layout.Error.Space);
        }
        let is_column = axis match {
            layout.FlexAxis.Row() => false,
            layout.FlexAxis.Column() => true,
        };
        var i: i64 = 0;
        while i < count {
            let w = self.widgets.at(i).*;
            let sz = w.measure(avail);
            if is_column {
                items.push(layout.FlexItem.fixed_with_cross(sz.height, sz.width));
            } else {
                items.push(layout.FlexItem.fixed_with_cross(sz.width, sz.height));
            }
            rects.push(layout.Rect.empty());
            i += 1;
        }
        layout.layout_flex(
            bounds,
            axis,
            items.as_slice(),
            gap,
            layout.Align.Start,
            cross_align,
            rects.as_mut_slice(),
        )!;
        i = 0;
        while i < count {
            let w = self.widgets.at(i).*;
            let old_b = w.bounds();
            self.dirty.mark_dirty(old_b);
            let r = rects.at(i).*;
            w.layout(r);
            var m = self.widget_meta.at(i).*;
            if !m.has_custom_clip {
                m.clip = bounds;
                m.has_container_clip = true;
            }
            self.widget_meta.at_mut(i).* = m;
            i += 1;
        }
        self.rebuild_hit_regions();
        self.dirty.mark_dirty(bounds);
        self.needs_repaint = true;
        return ();
    }

    pub fn layout_flex_items(
        self~,
        bounds: layout.Rect,
        axis: layout.FlexAxis,
        items: Vec<layout.FlexItem>,
        gap: i64,
        main_align: layout.Align,
        cross_align: layout.Align,
    ) -> ()!layout.Error {
        self.sync_meta_from_hit_regions();
        let count = self.widgets.len();
        if items.len() != count {
            return .err(layout.Error.Output);
        }
        if count == 0 {
            self.hit_regions.truncate(0);
            return ();
        }
        var rects: Vec<layout.Rect> = Vec.new();
        if !rects.reserve(count) {
            return .err(layout.Error.Space);
        }
        var i: i64 = 0;
        while i < count {
            rects.push(layout.Rect.empty());
            i += 1;
        }
        layout.layout_flex(
            bounds,
            axis,
            items.as_slice(),
            gap,
            main_align,
            cross_align,
            rects.as_mut_slice(),
        )!;
        i = 0;
        while i < count {
            let w = self.widgets.at(i).*;
            let old_b = w.bounds();
            self.dirty.mark_dirty(old_b);
            let r = rects.at(i).*;
            w.layout(r);
            var m = self.widget_meta.at(i).*;
            if !m.has_custom_clip {
                m.clip = bounds;
                m.has_container_clip = true;
            }
            self.widget_meta.at_mut(i).* = m;
            i += 1;
        }
        self.rebuild_hit_regions();
        self.dirty.mark_dirty(bounds);
        self.needs_repaint = true;
        return ();
    }

    pub fn dispatch_event(self~, event: input.InputEvent) -> bool {
        var handled = false;
        var pending_cb: Option<(dyn Fn^() -> ())@w> = Option.None();

        event match {
            input.InputEvent.KeyDown(key, mods) => {
                self.sync_meta_from_hit_regions();
                let prev_focus = self.focus.focused_id();
                if self.focus.handle_key(key, mods) {
                    self.sync_focus_flags();
                    self.mark_focus_transition_dirty(prev_focus);
                    self.needs_repaint = true;
                    handled = true;
                } else {
                    self.focus.focused_id() match {
                        Option.Some(fid) => {
                            let idx = self.find_widget_index(fid);
                            if idx >= 0 && self.is_widget_enabled(idx) {
                                let w = self.widgets.at(idx).*;
                                let out = w.handle_event(input.InputEvent.KeyDown(key, mods), true);
                                if out.handled {
                                    handled = true;
                                }
                                if out.needs_repaint {
                                    self.mark_widget_dirty(idx);
                                    self.needs_repaint = true;
                                }
                                pending_cb = out.deferred_callback;
                            }
                        }
                        Option.None() => {}
                    };
                }
            }
            input.InputEvent.PointerDown(x, y, button) => {
                let prev_focus = self.focus.focused_id();
                let hit_opt = input.hit_test(self.hit_regions.as_slice(), x, y);
                let hit_id = hit_opt match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if self.captured_id >= 0 && self.captured_id != hit_id {
                    let prev_cap_idx = self.find_widget_index(self.captured_id);
                    if prev_cap_idx >= 0 {
                        let prev_w = self.widgets.at(prev_cap_idx).*;
                        let prev_foc = self.focus.is_focused(self.captured_id);
                        let cancel_out = prev_w.handle_event(
                            input.InputEvent.PointerUp(offscreen_coord(), offscreen_coord(), button),
                            prev_foc,
                        );
                        if cancel_out.needs_repaint {
                            self.mark_widget_dirty(prev_cap_idx);
                            self.needs_repaint = true;
                        }
                    }
                }
                if hit_id != self.hovered_id {
                    if self.hovered_id >= 0 {
                        let old_idx = self.find_widget_index(self.hovered_id);
                        if old_idx >= 0 {
                            let old_w = self.widgets.at(old_idx).*;
                            let old_foc = self.focus.is_focused(self.hovered_id);
                            let leave_out = old_w.handle_event(
                                input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                old_foc,
                            );
                            if leave_out.needs_repaint {
                                self.mark_widget_dirty(old_idx);
                                self.needs_repaint = true;
                            }
                        }
                    }
                    self.hovered_id = hit_id;
                }
                self.captured_id = hit_id;
                hit_opt match {
                    Option.Some(hid) => {
                        let idx = self.find_widget_index(hid);
                        if idx >= 0 {
                            let w = self.widgets.at(idx).*;
                            if w.is_focusable() && self.is_widget_enabled(idx) {
                                let _ = self.focus.set_focus(hid);
                                self.sync_focus_flags();
                            }
                            let is_foc = self.focus.is_focused(hid);
                            let out = w.handle_event(input.InputEvent.PointerDown(x, y, button), is_foc);
                            if out.request_focus && w.is_focusable() && self.is_widget_enabled(idx) {
                                let _ = self.focus.set_focus(hid);
                                self.sync_focus_flags();
                            }
                            if out.handled {
                                handled = true;
                            }
                            if out.needs_repaint {
                                self.mark_widget_dirty(idx);
                                self.needs_repaint = true;
                            }
                            pending_cb = out.deferred_callback;
                        } else {
                            self.captured_id = -1;
                            self.hovered_id = -1;
                        }
                    }
                    Option.None() => {
                        if self.focus.blur() {
                            self.sync_focus_flags();
                            self.needs_repaint = true;
                        }
                    }
                };
                self.mark_focus_transition_dirty(prev_focus);
            }
            input.InputEvent.PointerMove(x, y) => {
                let hit_id = input.hit_test(self.hit_regions.as_slice(), x, y) match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if hit_id != self.hovered_id {
                    if self.hovered_id >= 0 {
                        let old_idx = self.find_widget_index(self.hovered_id);
                        if old_idx >= 0 {
                            let old_w = self.widgets.at(old_idx).*;
                            let old_foc = self.focus.is_focused(self.hovered_id);
                            let leave_out = old_w.handle_event(
                                input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                old_foc,
                            );
                            if leave_out.handled {
                                handled = true;
                            }
                            if leave_out.needs_repaint {
                                self.mark_widget_dirty(old_idx);
                                self.needs_repaint = true;
                            }
                        }
                    }
                    self.hovered_id = hit_id;
                }
                if hit_id >= 0 {
                    let hit_idx = self.find_widget_index(hit_id);
                    if hit_idx >= 0 {
                        let hit_w = self.widgets.at(hit_idx).*;
                        let hit_foc = self.focus.is_focused(hit_id);
                        let out = hit_w.handle_event(input.InputEvent.PointerMove(x, y), hit_foc);
                        if out.handled {
                            handled = true;
                        }
                        if out.needs_repaint {
                            self.mark_widget_dirty(hit_idx);
                            self.needs_repaint = true;
                        }
                    } else {
                        self.hovered_id = -1;
                    }
                }
            }
            input.InputEvent.PointerUp(x, y, button) => {
                let prev_focus = self.focus.focused_id();
                let cap_id = self.captured_id;
                self.captured_id = -1;
                if cap_id >= 0 {
                    let idx = self.find_widget_index(cap_id);
                    if idx >= 0 {
                        let w = self.widgets.at(idx).*;
                        let is_foc = self.focus.is_focused(cap_id);
                        let up_ev = if self.is_point_inside_widget_hit_region(idx, x, y) {
                            input.InputEvent.PointerUp(x, y, button);
                        } else {
                            input.InputEvent.PointerUp(offscreen_coord(), offscreen_coord(), button);
                        };
                        let out = w.handle_event(up_ev, is_foc);
                        if out.handled {
                            handled = true;
                        }
                        if out.needs_repaint {
                            self.mark_widget_dirty(idx);
                            self.needs_repaint = true;
                        }
                        if out.request_focus && w.is_focusable() && self.is_widget_enabled(idx) {
                            let _ = self.focus.set_focus(cap_id);
                            self.sync_focus_flags();
                        }
                        pending_cb = out.deferred_callback;
                    }
                }
                let next_hit = input.hit_test(self.hit_regions.as_slice(), x, y) match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if next_hit != self.hovered_id {
                    if self.hovered_id >= 0 {
                        let old_idx = self.find_widget_index(self.hovered_id);
                        if old_idx >= 0 {
                            let old_w = self.widgets.at(old_idx).*;
                            let old_foc = self.focus.is_focused(self.hovered_id);
                            let leave_out = old_w.handle_event(
                                input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                old_foc,
                            );
                            if leave_out.needs_repaint {
                                self.mark_widget_dirty(old_idx);
                                self.needs_repaint = true;
                            }
                        }
                    }
                    self.hovered_id = next_hit;
                    if next_hit >= 0 {
                        let next_idx = self.find_widget_index(next_hit);
                        if next_idx >= 0 {
                            let next_w = self.widgets.at(next_idx).*;
                            let next_foc = self.focus.is_focused(next_hit);
                            let enter_out = next_w.handle_event(
                                input.InputEvent.PointerMove(x, y),
                                next_foc,
                            );
                            if enter_out.needs_repaint {
                                self.mark_widget_dirty(next_idx);
                                self.needs_repaint = true;
                            }
                        } else {
                            self.hovered_id = -1;
                        }
                    }
                }
                self.mark_focus_transition_dirty(prev_focus);
            }
            input.InputEvent.Wheel(x, y, delta_y) => {
                var target = input.hit_test(self.hit_regions.as_slice(), x, y);
                target match {
                    Option.None() => { target = self.focus.focused_id(); }
                    Option.Some(_) => {}
                };
                target match {
                    Option.Some(tid) => {
                        let idx = self.find_widget_index(tid);
                        if idx >= 0 && self.is_widget_enabled(idx) {
                            let w = self.widgets.at(idx).*;
                            let is_foc = self.focus.is_focused(tid);
                            let out = w.handle_event(input.InputEvent.Wheel(x, y, delta_y), is_foc);
                            if out.handled {
                                handled = true;
                            }
                            if out.needs_repaint {
                                self.mark_widget_dirty(idx);
                                self.needs_repaint = true;
                            }
                            pending_cb = out.deferred_callback;
                        }
                    }
                    Option.None() => {}
                };
            }
        };

        pending_cb match {
            Option.Some(cb) => {
                cb();
            }
            Option.None() => {}
        };
        return handled;
    }

    fn get_widget_scoped(host: WidgetHost<@w>@w, idx: i64) -> Option<dyn UiWidget<@w>@w> with sync {
        if idx < 0 || idx >= host.widgets.len() {
            return Option.None();
        }
        return Option.Some(host.widgets.at(idx).*);
    }

    pub fn route_scoped(host: WidgetHost<@w>@w, event: input.InputEvent) -> EventOutcome<@w> with sync {
        var handled = false;
        var needs_repaint = false;
        var request_focus = false;
        var pending_cb: Option<(dyn Fn^() -> ())@w> = Option.None();

        event match {
            input.InputEvent.KeyDown(key, mods) => {
                host.sync_meta_from_hit_regions();
                let prev_focus = host.focus.focused_id();
                if host.focus.handle_key(key, mods) {
                    host.sync_focus_flags();
                    host.mark_focus_transition_dirty(prev_focus);
                    host.needs_repaint = true;
                    needs_repaint = true;
                    handled = true;
                } else {
                    host.focus.focused_id() match {
                        Option.Some(fid) => {
                            let idx = host.find_widget_index(fid);
                            if idx >= 0 && host.is_widget_enabled(idx) {
                                WidgetHost.<@w>.get_widget_scoped(host, idx) match {
                                    Option.Some(w) => {
                                        let out = w.handle_event(input.InputEvent.KeyDown(key, mods), true);
                                        if out.handled {
                                            handled = true;
                                        }
                                        if out.needs_repaint {
                                            host.mark_widget_dirty(idx);
                                            host.needs_repaint = true;
                                            needs_repaint = true;
                                        }
                                        if out.request_focus {
                                            request_focus = true;
                                        }
                                        pending_cb = out.deferred_callback;
                                    }
                                    Option.None() => {}
                                };
                            }
                        }
                        Option.None() => {}
                    };
                }
            }
            input.InputEvent.PointerDown(x, y, button) => {
                let prev_focus = host.focus.focused_id();
                let hit_opt = input.hit_test(host.hit_regions.as_slice(), x, y);
                let hit_id = hit_opt match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if host.captured_id >= 0 && host.captured_id != hit_id {
                    let prev_cap_idx = host.find_widget_index(host.captured_id);
                    WidgetHost.<@w>.get_widget_scoped(host, prev_cap_idx) match {
                        Option.Some(prev_w) => {
                            let prev_foc = host.focus.is_focused(host.captured_id);
                            let cancel_out = prev_w.handle_event(
                                input.InputEvent.PointerUp(offscreen_coord(), offscreen_coord(), button),
                                prev_foc,
                            );
                            if cancel_out.needs_repaint {
                                host.mark_widget_dirty(prev_cap_idx);
                                host.needs_repaint = true;
                                needs_repaint = true;
                            }
                        }
                        Option.None() => {}
                    };
                }
                if hit_id != host.hovered_id {
                    if host.hovered_id >= 0 {
                        let old_idx = host.find_widget_index(host.hovered_id);
                        WidgetHost.<@w>.get_widget_scoped(host, old_idx) match {
                            Option.Some(old_w) => {
                                let old_foc = host.focus.is_focused(host.hovered_id);
                                let leave_out = old_w.handle_event(
                                    input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                    old_foc,
                                );
                                if leave_out.needs_repaint {
                                    host.mark_widget_dirty(old_idx);
                                    host.needs_repaint = true;
                                    needs_repaint = true;
                                }
                            }
                            Option.None() => {}
                        };
                    }
                    host.hovered_id = hit_id;
                }
                host.captured_id = hit_id;
                hit_opt match {
                    Option.Some(hid) => {
                        let idx = host.find_widget_index(hid);
                        WidgetHost.<@w>.get_widget_scoped(host, idx) match {
                            Option.Some(w) => {
                                if w.is_focusable() && host.is_widget_enabled(idx) {
                                    let _ = host.focus.set_focus(hid);
                                    host.sync_focus_flags();
                                }
                                let is_foc = host.focus.is_focused(hid);
                                let out = w.handle_event(input.InputEvent.PointerDown(x, y, button), is_foc);
                                if out.request_focus && w.is_focusable() && host.is_widget_enabled(idx) {
                                    let _ = host.focus.set_focus(hid);
                                    host.sync_focus_flags();
                                    request_focus = true;
                                }
                                if out.handled {
                                    handled = true;
                                }
                                if out.needs_repaint {
                                    host.mark_widget_dirty(idx);
                                    host.needs_repaint = true;
                                    needs_repaint = true;
                                }
                                pending_cb = out.deferred_callback;
                            }
                            Option.None() => {
                                host.captured_id = -1;
                                host.hovered_id = -1;
                            }
                        };
                    }
                    Option.None() => {
                        if host.focus.blur() {
                            host.sync_focus_flags();
                            host.needs_repaint = true;
                            needs_repaint = true;
                        }
                    }
                };
                host.mark_focus_transition_dirty(prev_focus);
            }
            input.InputEvent.PointerMove(x, y) => {
                let hit_id = input.hit_test(host.hit_regions.as_slice(), x, y) match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if hit_id != host.hovered_id {
                    if host.hovered_id >= 0 {
                        let old_idx = host.find_widget_index(host.hovered_id);
                        WidgetHost.<@w>.get_widget_scoped(host, old_idx) match {
                            Option.Some(old_w) => {
                                let old_foc = host.focus.is_focused(host.hovered_id);
                                let leave_out = old_w.handle_event(
                                    input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                    old_foc,
                                );
                                if leave_out.handled {
                                    handled = true;
                                }
                                if leave_out.needs_repaint {
                                    host.mark_widget_dirty(old_idx);
                                    host.needs_repaint = true;
                                    needs_repaint = true;
                                }
                            }
                            Option.None() => {}
                        };
                    }
                    host.hovered_id = hit_id;
                }
                if hit_id >= 0 {
                    let hit_idx = host.find_widget_index(hit_id);
                    WidgetHost.<@w>.get_widget_scoped(host, hit_idx) match {
                        Option.Some(hit_w) => {
                            let hit_foc = host.focus.is_focused(hit_id);
                            let out = hit_w.handle_event(input.InputEvent.PointerMove(x, y), hit_foc);
                            if out.handled {
                                handled = true;
                            }
                            if out.needs_repaint {
                                host.mark_widget_dirty(hit_idx);
                                host.needs_repaint = true;
                                needs_repaint = true;
                            }
                        }
                        Option.None() => {
                            host.hovered_id = -1;
                        }
                    };
                }
            }
            input.InputEvent.PointerUp(x, y, button) => {
                let prev_focus = host.focus.focused_id();
                let cap_id = host.captured_id;
                host.captured_id = -1;
                if cap_id >= 0 {
                    let idx = host.find_widget_index(cap_id);
                    WidgetHost.<@w>.get_widget_scoped(host, idx) match {
                        Option.Some(w) => {
                            let is_foc = host.focus.is_focused(cap_id);
                            let up_ev = if host.is_point_inside_widget_hit_region(idx, x, y) {
                                input.InputEvent.PointerUp(x, y, button);
                            } else {
                                input.InputEvent.PointerUp(offscreen_coord(), offscreen_coord(), button);
                            };
                            let out = w.handle_event(up_ev, is_foc);
                            if out.handled {
                                handled = true;
                            }
                            if out.needs_repaint {
                                host.mark_widget_dirty(idx);
                                host.needs_repaint = true;
                                needs_repaint = true;
                            }
                            if out.request_focus && w.is_focusable() && host.is_widget_enabled(idx) {
                                let _ = host.focus.set_focus(cap_id);
                                host.sync_focus_flags();
                                request_focus = true;
                            }
                            pending_cb = out.deferred_callback;
                        }
                        Option.None() => {}
                    };
                }
                let next_hit = input.hit_test(host.hit_regions.as_slice(), x, y) match {
                    Option.Some(id) => id,
                    Option.None() => -1,
                };
                if next_hit != host.hovered_id {
                    if host.hovered_id >= 0 {
                        let old_idx = host.find_widget_index(host.hovered_id);
                        WidgetHost.<@w>.get_widget_scoped(host, old_idx) match {
                            Option.Some(old_w) => {
                                let old_foc = host.focus.is_focused(host.hovered_id);
                                let leave_out = old_w.handle_event(
                                    input.InputEvent.PointerMove(offscreen_coord(), offscreen_coord()),
                                    old_foc,
                                );
                                if leave_out.needs_repaint {
                                    host.mark_widget_dirty(old_idx);
                                    host.needs_repaint = true;
                                    needs_repaint = true;
                                }
                            }
                            Option.None() => {}
                        };
                    }
                    host.hovered_id = next_hit;
                    if next_hit >= 0 {
                        let next_idx = host.find_widget_index(next_hit);
                        WidgetHost.<@w>.get_widget_scoped(host, next_idx) match {
                            Option.Some(next_w) => {
                                let next_foc = host.focus.is_focused(next_hit);
                                let enter_out = next_w.handle_event(
                                    input.InputEvent.PointerMove(x, y),
                                    next_foc,
                                );
                                if enter_out.needs_repaint {
                                    host.mark_widget_dirty(next_idx);
                                    host.needs_repaint = true;
                                    needs_repaint = true;
                                }
                            }
                            Option.None() => {
                                host.hovered_id = -1;
                            }
                        };
                    }
                }
                host.mark_focus_transition_dirty(prev_focus);
            }
            input.InputEvent.Wheel(x, y, delta_y) => {
                var target = input.hit_test(host.hit_regions.as_slice(), x, y);
                target match {
                    Option.None() => { target = host.focus.focused_id(); }
                    Option.Some(_) => {}
                };
                target match {
                    Option.Some(tid) => {
                        let idx = host.find_widget_index(tid);
                        if idx >= 0 && host.is_widget_enabled(idx) {
                            WidgetHost.<@w>.get_widget_scoped(host, idx) match {
                                Option.Some(w) => {
                                    let is_foc = host.focus.is_focused(tid);
                                    let out = w.handle_event(input.InputEvent.Wheel(x, y, delta_y), is_foc);
                                    if out.handled {
                                        handled = true;
                                    }
                                    if out.needs_repaint {
                                        host.mark_widget_dirty(idx);
                                        host.needs_repaint = true;
                                        needs_repaint = true;
                                    }
                                    pending_cb = out.deferred_callback;
                                }
                                Option.None() => {}
                            };
                        }
                    }
                    Option.None() => {}
                };
            }
        };

        return EventOutcome {
            handled: handled,
            needs_repaint: needs_repaint,
            request_focus: request_focus,
            deferred_callback: pending_cb,
        };
    }

    pub fn dispatch_scoped(host: WidgetHost<@w>@w, event: input.InputEvent) -> bool {
        let out = WidgetHost.<@w>.route_scoped(host, event);
        let _ = out.run_callback();
        return out.handled;
    }

    pub fn paint(self~, clip_bounds: layout.Rect) {
        self.sync_meta_from_hit_regions();
        self.paint_list.clear();
        self.paint_list.push_clip(clip_bounds);
        self.ensure_paint_order();
        let count = self.paint_order_indices.len();
        let w_len = self.widgets.len();
        var k: i64 = 0;
        while k < count {
            let idx = self.paint_order_indices.at(k).*;
            if idx >= 0 && idx < w_len {
                let w_clip = self.effective_widget_clip(idx);
                clip_bounds.intersect(w_clip) match {
                    .ok(eff_clip) => {
                        if !eff_clip.is_empty() {
                            let w = self.widgets.at(idx).*;
                            let is_foc = self.focus.is_focused(w.widget_id());
                            self.paint_list.push_clip(eff_clip);
                            w.paint(self.paint_list~, is_foc);
                            self.paint_list.pop_clip();
                        }
                    }
                    .err(_) => {}
                };
            }
            k += 1;
        }
        self.paint_list.pop_clip();
        self.dirty.clear();
        self.needs_repaint = false;
    }

    pub fn paint_dirty<@s>(self~, surface: raster.Surface~s, bg_color: raster.Color) -> i64 {
        self.sync_meta_from_hit_regions();
        let surf_bounds = surface.bounds();
        var dirty_rect = layout.Rect.empty();
        self.dirty.take_clamped(surf_bounds) match {
            Option.Some(r) => { dirty_rect = r; }
            Option.None() => {
                self.needs_repaint = false;
                return 0;
            }
        };
        self.paint_list.clear();
        self.paint_list.push_clip(dirty_rect);
        self.paint_list.fill_rect(dirty_rect, bg_color, false);
        self.ensure_paint_order();
        let count = self.paint_order_indices.len();
        let w_len = self.widgets.len();
        var k: i64 = 0;
        while k < count {
            let idx = self.paint_order_indices.at(k).*;
            if idx >= 0 && idx < w_len {
                let w_clip = self.effective_widget_clip(idx);
                dirty_rect.intersect(w_clip) match {
                    .ok(eff_clip) => {
                        if !eff_clip.is_empty() {
                            let w = self.widgets.at(idx).*;
                            let is_foc = self.focus.is_focused(w.widget_id());
                            self.paint_list.push_clip(eff_clip);
                            w.paint(self.paint_list~, is_foc);
                            self.paint_list.pop_clip();
                        }
                    }
                    .err(_) => {}
                };
            }
            k += 1;
        }
        self.paint_list.pop_clip();
        self.needs_repaint = false;
        return raster.rasterize_dirty(surface, self.paint_list.commands(), dirty_rect) match {
            .ok(executed) => executed,
            .err(_) => 0,
        };
    }

    pub fn rasterize<@s>(self^, surface: raster.Surface~s) -> u64!raster.Error {
        return raster.rasterize_paint_list(surface, self.paint_list^);
    }
}
