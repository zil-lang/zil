// Retained ZUI architecture primitives:
// - `DirtyTracker`: dirty-region accumulation, generation tracking, and clamped consumption
// - `ZOrderCache`: cached ascending draw-order & reverse hit-order without per-frame re-sorting
// - `Theme`: structured UI design tokens with `Theme.dark()` and `Theme.light()` presets
// - `Utf8TextBuffer`: UTF-8 scalar-boundary safe single-line text editing model with selection

import std.ui_font as font;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.utf8;

fn smaller(a: i64, b: i64) -> i64 {
    if a < b { return a; }
    return b;
}

fn larger(a: i64, b: i64) -> i64 {
    if a > b { return a; }
    return b;
}

fn i64_max() -> i64 {
    return 9223372036854775807;
}

fn i64_min() -> i64 {
    return -9223372036854775807 - 1;
}

fn sat_add_i64(a: i64, b: i64) -> i64 {
    let max_v = i64_max();
    if b > 0 && a > max_v - b {
        return max_v;
    }
    let min_v = i64_min();
    if b < 0 && a < min_v - b {
        return min_v;
    }
    return a + b;
}

fn sat_span_i64(lo: i64, hi: i64) -> i64 {
    if hi <= lo {
        return 0;
    }
    let max_v = i64_max();
    if lo < 0 && hi > max_v + lo {
        return max_v;
    }
    return hi - lo;
}

// ---------------------------------------------------------------------------
// DirtyTracker
// ---------------------------------------------------------------------------

pub struct DirtyTracker {
    empty: bool,
    min_x: i64,
    min_y: i64,
    max_x: i64,
    max_y: i64,
    generation: i64,
}

impl DirtyTracker {
    pub fn new() -> DirtyTracker {
        return DirtyTracker {
            empty: true,
            min_x: 0,
            min_y: 0,
            max_x: 0,
            max_y: 0,
            generation: 0,
        };
    }

    pub fn is_dirty(self^) -> bool {
        return !self.empty;
    }

    pub fn dirty_rect(self^) -> layout.Rect {
        if self.empty {
            return layout.Rect.empty();
        }
        return layout.Rect {
            x: self.min_x,
            y: self.min_y,
            width: sat_span_i64(self.min_x, self.max_x),
            height: sat_span_i64(self.min_y, self.max_y),
        };
    }

    pub fn generation(self^) -> i64 {
        return self.generation;
    }

    pub fn clear(self~) {
        self.empty = true;
        self.min_x = 0;
        self.min_y = 0;
        self.max_x = 0;
        self.max_y = 0;
    }

    pub fn mark_dirty(self~, r: layout.Rect) {
        if r.width <= 0 || r.height <= 0 {
            return ();
        }
        let r_max_x = sat_add_i64(r.x, r.width);
        let r_max_y = sat_add_i64(r.y, r.height);
        if r_max_x <= r.x || r_max_y <= r.y {
            return ();
        }
        if self.empty {
            self.min_x = r.x;
            self.min_y = r.y;
            self.max_x = r_max_x;
            self.max_y = r_max_y;
            self.empty = false;
            self.generation += 1;
            return ();
        }
        self.min_x = smaller(self.min_x, r.x);
        self.min_y = smaller(self.min_y, r.y);
        self.max_x = larger(self.max_x, r_max_x);
        self.max_y = larger(self.max_y, r_max_y);
        self.generation += 1;
    }

    pub fn mark_full(self~, w: i64, h: i64) {
        if w <= 0 || h <= 0 {
            return ();
        }
        self.mark_dirty(layout.Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        });
    }

    pub fn take_dirty(self~) -> Option<layout.Rect> {
        if self.empty {
            return Option.None();
        }
        let r = self.dirty_rect();
        self.clear();
        return Option.Some(r);
    }

    pub fn take_clamped(self~, bounds: layout.Rect) -> Option<layout.Rect> {
        if self.empty {
            return Option.None();
        }
        let cur_min_x = self.min_x;
        let cur_min_y = self.min_y;
        let cur_max_x = self.max_x;
        let cur_max_y = self.max_y;
        self.clear();
        if !layout.valid(bounds) || bounds.width <= 0 || bounds.height <= 0 {
            return Option.None();
        }
        let b_max_x = sat_add_i64(bounds.x, bounds.width);
        let b_max_y = sat_add_i64(bounds.y, bounds.height);
        let cx0 = larger(cur_min_x, bounds.x);
        let cy0 = larger(cur_min_y, bounds.y);
        let cx1 = smaller(cur_max_x, b_max_x);
        let cy1 = smaller(cur_max_y, b_max_y);
        if cx1 <= cx0 || cy1 <= cy0 {
            return Option.None();
        }
        return Option.Some(layout.Rect {
            x: cx0,
            y: cy0,
            width: sat_span_i64(cx0, cx1),
            height: sat_span_i64(cy0, cy1),
        });
    }
}

// ---------------------------------------------------------------------------
// ZOrderCache
// ---------------------------------------------------------------------------

pub struct ZEntry {
    pub id: i64,
    pub mount_index: i64,
    pub z_order: i64,
}

fn entry_less(a: ZEntry, b: ZEntry) -> bool {
    if a.z_order != b.z_order {
        return a.z_order < b.z_order;
    }
    return a.mount_index < b.mount_index;
}

pub struct ZOrderCache {
    entries: Vec<ZEntry>,
    sorted_order: Vec<i64>,
    dirty: bool,
    sort_count: i64,
    next_mount_index: i64,
}

impl ZOrderCache {
    pub fn new() -> ZOrderCache {
        return ZOrderCache {
            entries: Vec.new(),
            sorted_order: Vec.new(),
            dirty: false,
            sort_count: 0,
            next_mount_index: 0,
        };
    }

    pub fn len(self^) -> i64 {
        return self.entries.len();
    }

    pub fn is_empty(self^) -> bool {
        return self.entries.len() == 0;
    }

    pub fn is_dirty(self^) -> bool {
        return self.dirty;
    }

    pub fn sort_runs(self^) -> i64 {
        return self.sort_count;
    }

    fn find_index(self^, id: i64) -> i64 {
        var i: i64 = 0;
        let n = self.entries.len();
        while i < n {
            if self.entries.at(i).*.id == id {
                return i;
            }
            i += 1;
        }
        return -1;
    }

    pub fn clear(self~) {
        self.entries.truncate(0);
        self.sorted_order.truncate(0);
        self.dirty = false;
    }

    // Registers a widget/node ID with a z-order.
    // Rejects negative IDs (`id < 0`) and duplicate IDs.
    pub fn register(self~, id: i64, z_order: i64) -> bool {
        if id < 0 {
            return false;
        }
        if self.find_index(id) >= 0 {
            return false;
        }
        let mount_idx = self.next_mount_index;
        self.next_mount_index += 1;
        self.entries.push(ZEntry {
            id: id,
            mount_index: mount_idx,
            z_order: z_order,
        });
        self.dirty = true;
        return true;
    }

    pub fn unregister(self~, id: i64) -> bool {
        let idx = self.find_index(id);
        if idx < 0 {
            return false;
        }
        let last_idx = self.entries.len() - 1;
        if idx != last_idx {
            let last_entry = self.entries.at(last_idx).*;
            self.entries.at_mut(idx).* = last_entry;
        }
        let _ = self.entries.pop();
        self.dirty = true;
        return true;
    }

    pub fn set_z_order(self~, id: i64, z_order: i64) -> bool {
        let idx = self.find_index(id);
        if idx < 0 {
            return false;
        }
        let cur = self.entries.at(idx).*;
        if cur.z_order == z_order {
            return true;
        }
        self.entries.at_mut(idx).* = ZEntry {
            id: cur.id,
            mount_index: cur.mount_index,
            z_order: z_order,
        };
        self.dirty = true;
        return true;
    }

    pub fn ensure_sorted(self~) {
        if !self.dirty {
            return ();
        }
        let n = self.entries.len();
        // In-place Knuth-gap shell sort on the strict total order (z_order, mount_index).
        var gap: i64 = 1;
        while gap < n / 3 {
            gap = gap * 3 + 1;
        }
        while gap >= 1 {
            var i = gap;
            while i < n {
                let key = self.entries.at(i).*;
                var j = i;
                while j >= gap {
                    let prev = self.entries.at(j - gap).*;
                    if entry_less(key, prev) {
                        self.entries.at_mut(j).* = prev;
                        j -= gap;
                    } else {
                        break;
                    }
                }
                self.entries.at_mut(j).* = key;
                i += 1;
            }
            gap = gap / 3;
        }

        self.sorted_order.truncate(0);
        if n > 0 {
            let _ = self.sorted_order.reserve(n);
            var k: i64 = 0;
            while k < n {
                self.sorted_order.push(self.entries.at(k).*.id);
                k += 1;
            }
        }
        self.dirty = false;
        self.sort_count += 1;
    }

    pub fn draw_order(self~) -> [i64]^ {
        self.ensure_sorted();
        return self.sorted_order.as_slice();
    }

    // Reverse hit-test traversal without reallocating: rank 0 is the topmost widget ID.
    // Returns -1 when rank is out of range.
    pub fn hit_order_at(self~, rank: i64) -> i64 {
        self.ensure_sorted();
        let n = self.sorted_order.len();
        if rank < 0 || rank >= n {
            return -1;
        }
        return self.sorted_order.at(n - 1 - rank).*;
    }
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

pub struct Theme {
    pub bg: raster.Color,
    pub surface: raster.Color,
    pub surface_alt: raster.Color,
    pub border: raster.Color,
    pub border_focus: raster.Color,
    pub text: raster.Color,
    pub text_muted: raster.Color,
    pub accent: raster.Color,
    pub accent_hover: raster.Color,
    pub danger: raster.Color,
    pub padding: i64,
    pub gap: i64,
    pub radius: i64,
    pub font_scale: i64,
}

impl Theme {
    pub fn dark() -> Theme {
        return Theme {
            bg: raster.Color.rgb(18u8, 20u8, 26u8),
            surface: raster.Color.rgb(28u8, 32u8, 42u8),
            surface_alt: raster.Color.rgb(38u8, 43u8, 56u8),
            border: raster.Color.rgb(64u8, 72u8, 92u8),
            border_focus: raster.Color.rgb(96u8, 165u8, 250u8),
            text: raster.Color.rgb(236u8, 240u8, 248u8),
            text_muted: raster.Color.rgb(148u8, 160u8, 184u8),
            accent: raster.Color.rgb(59u8, 130u8, 246u8),
            accent_hover: raster.Color.rgb(96u8, 165u8, 250u8),
            danger: raster.Color.rgb(239u8, 68u8, 68u8),
            padding: 12,
            gap: 8,
            radius: 4,
            font_scale: 1,
        };
    }

    pub fn light() -> Theme {
        return Theme {
            bg: raster.Color.rgb(245u8, 247u8, 250u8),
            surface: raster.Color.rgb(255u8, 255u8, 255u8),
            surface_alt: raster.Color.rgb(235u8, 239u8, 245u8),
            border: raster.Color.rgb(203u8, 213u8, 225u8),
            border_focus: raster.Color.rgb(37u8, 99u8, 235u8),
            text: raster.Color.rgb(20u8, 24u8, 34u8),
            text_muted: raster.Color.rgb(100u8, 116u8, 139u8),
            accent: raster.Color.rgb(37u8, 99u8, 235u8),
            accent_hover: raster.Color.rgb(29u8, 78u8, 216u8),
            danger: raster.Color.rgb(220u8, 38u8, 38u8),
            padding: 12,
            gap: 8,
            radius: 4,
            font_scale: 1,
        };
    }
}

// ---------------------------------------------------------------------------
// Utf8TextBuffer
// ---------------------------------------------------------------------------

fn filter_valid_utf8(src: [u8]^) -> Vec<u8> {
    var out: Vec<u8> = Vec.new();
    let n = src.len();
    if n <= 0 {
        return out;
    }
    let _ = out.reserve(n);
    if utf8.is_valid(src) {
        var i: i64 = 0;
        while i < n {
            out.push(src[i]);
            i += 1;
        }
        return out;
    }
    var i: i64 = 0;
    while i < n {
        let sc = utf8.decode(src, i);
        if sc.status == 1 && sc.next > i && sc.next <= n {
            var k = i;
            while k < sc.next {
                out.push(src[k]);
                k += 1;
            }
            i = sc.next;
        } else {
            i += 1;
        }
    }
    return out;
}

pub struct Utf8TextBuffer {
    bytes: Vec<u8>,
    cursor: i64,
    anchor: i64,
}

impl Utf8TextBuffer {
    pub fn new() -> Utf8TextBuffer {
        return Utf8TextBuffer {
            bytes: Vec.new(),
            cursor: 0,
            anchor: 0,
        };
    }

    pub fn from_bytes(src: [u8]^) -> Utf8TextBuffer {
        let clean = filter_valid_utf8(src);
        let end = clean.len();
        return Utf8TextBuffer {
            bytes: clean,
            cursor: end,
            anchor: end,
        };
    }

    pub fn len_bytes(self^) -> i64 {
        return self.bytes.len();
    }

    pub fn len_chars(self^) -> i64 {
        return font.count_codepoints(self.bytes.as_slice());
    }

    pub fn cursor_byte(self^) -> i64 {
        return self.cursor;
    }

    pub fn anchor_byte(self^) -> i64 {
        return self.anchor;
    }

    pub fn has_selection(self^) -> bool {
        return self.cursor != self.anchor;
    }

    pub fn as_bytes(self^) -> [u8]^ {
        return self.bytes.as_slice();
    }

    fn selection_bounds(self^) -> (i64, i64) {
        if self.cursor <= self.anchor {
            return (self.cursor, self.anchor);
        }
        return (self.anchor, self.cursor);
    }

    fn delete_range(self~, lo: i64, hi: i64) {
        let n = self.bytes.len();
        if lo < 0 || hi <= lo || hi > n {
            return ();
        }
        let removed = hi - lo;
        var i = hi;
        while i < n {
            let b = self.bytes.at(i).*;
            self.bytes.at_mut(i - removed).* = b;
            i += 1;
        }
        self.bytes.truncate(n - removed);
        self.cursor = lo;
        self.anchor = lo;
    }

    fn splice_valid_bytes(self~, ins: [u8]^) {
        let ins_len = ins.len();
        if ins_len <= 0 {
            return ();
        }
        let old_len = self.bytes.len();
        let pos = self.cursor;
        let new_len = old_len + ins_len;
        let _ = self.bytes.reserve(new_len);
        var pad: i64 = 0;
        while pad < ins_len {
            self.bytes.push(0u8);
            pad += 1;
        }
        // Shift tail [pos..old_len) right by ins_len
        var src_i = old_len - 1;
        while src_i >= pos {
            let b = self.bytes.at(src_i).*;
            self.bytes.at_mut(src_i + ins_len).* = b;
            src_i -= 1;
        }
        var k: i64 = 0;
        while k < ins_len {
            self.bytes.at_mut(pos + k).* = ins[k];
            k += 1;
        }
        self.cursor = pos + ins_len;
        self.anchor = self.cursor;
    }

    pub fn insert_bytes(self~, s: [u8]^) {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds();
            self.delete_range(lo, hi);
        }
        if s.len() <= 0 {
            return ();
        }
        if utf8.is_valid(s) {
            self.splice_valid_bytes(s);
        } else {
            let clean = filter_valid_utf8(s);
            self.splice_valid_bytes(clean.as_slice());
        }
    }

    pub fn backspace(self~) -> bool {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds();
            self.delete_range(lo, hi);
            return true;
        }
        let cur = self.cursor;
        if cur <= 0 {
            return false;
        }
        let prev = font.prev_utf8_codepoint_start(self.bytes.as_slice(), cur);
        self.delete_range(prev, cur);
        return true;
    }

    pub fn delete_forward(self~) -> bool {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds();
            self.delete_range(lo, hi);
            return true;
        }
        let cur = self.cursor;
        if cur >= self.bytes.len() {
            return false;
        }
        let next = font.next_utf8_codepoint_end(self.bytes.as_slice(), cur);
        self.delete_range(cur, next);
        return true;
    }

    pub fn move_left(self~, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let (lo, _) = self.selection_bounds();
            self.cursor = lo;
            self.anchor = lo;
            return ();
        }
        let next_pos = font.prev_utf8_codepoint_start(self.bytes.as_slice(), self.cursor);
        self.cursor = next_pos;
        if !extend_selection {
            self.anchor = self.cursor;
        }
    }

    pub fn move_right(self~, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let (_, hi) = self.selection_bounds();
            self.cursor = hi;
            self.anchor = hi;
            return ();
        }
        let next_pos = font.next_utf8_codepoint_end(self.bytes.as_slice(), self.cursor);
        self.cursor = next_pos;
        if !extend_selection {
            self.anchor = self.cursor;
        }
    }

    pub fn move_home(self~, extend_selection: bool) {
        self.cursor = 0;
        if !extend_selection {
            self.anchor = 0;
        }
    }

    pub fn move_end(self~, extend_selection: bool) {
        self.cursor = self.bytes.len();
        if !extend_selection {
            self.anchor = self.cursor;
        }
    }

    pub fn select_all(self~) {
        self.anchor = 0;
        self.cursor = self.bytes.len();
    }

    pub fn clear(self~) {
        self.bytes.truncate(0);
        self.cursor = 0;
        self.anchor = 0;
    }
}
