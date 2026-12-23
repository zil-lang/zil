// Retained ZUI architecture primitives:
// - `DirtyTracker`: dirty-region accumulation, generation tracking, and clamped consumption
// - `ZOrderCache`: cached ascending draw-order & reverse hit-order without per-frame re-sorting
// - `Theme`: structured UI design tokens with `Theme.dark()` and `Theme.light()` presets
// - `Utf8TextBuffer`: UTF-8 scalar-boundary safe single-line text editing model with selection

import std.ui_font as font
import std.ui_layout as layout
import std.ui_raster as raster
import std.utf8

fn smaller(a: i64, b: i64) -> i64 {
    if a < b { return a }
    return b
}

fn larger(a: i64, b: i64) -> i64 {
    if a > b { return a }
    return b
}

// ---------------------------------------------------------------------------
// DirtyTracker
// ---------------------------------------------------------------------------

pub struct DirtyTracker {
    empty: bool;
    rect: layout.Rect;
    generation: i64;
}

impl DirtyTracker {
    pub fn new() -> DirtyTracker {
        return DirtyTracker {
            empty: true,
            rect: layout.Rect.empty(),
            generation: 0,
        }
    }

    pub fn is_dirty(self^) -> bool {
        return !self.empty
    }

    pub fn dirty_rect(self^) -> layout.Rect {
        if self.empty {
            return layout.Rect.empty()
        }
        return self.rect
    }

    pub fn generation(self^) -> i64 {
        return self.generation
    }

    pub fn clear(self~) {
        self.empty = true
        self.rect = layout.Rect.empty()
    }

    pub fn mark_dirty(self~, r: layout.Rect) {
        if !layout.valid(r) || r.width <= 0 || r.height <= 0 {
            return ()
        }
        if self.empty {
            self.rect = r
            self.empty = false
            self.generation += 1
            return ()
        }
        let min_x = smaller(self.rect.x, r.x)
        let min_y = smaller(self.rect.y, r.y)
        let max_r = larger(self.rect.x + self.rect.width, r.x + r.width)
        let max_b = larger(self.rect.y + self.rect.height, r.y + r.height)
        let max_ext: i64 = 2147483647
        let w = smaller(max_ext, max_r - min_x)
        let h = smaller(max_ext, max_b - min_y)
        self.rect = layout.Rect { x: min_x, y: min_y, width: w, height: h }
        self.generation += 1
    }

    pub fn mark_full(self~, w: i64, h: i64) {
        if w <= 0 || h <= 0 {
            return ()
        }
        let max_ext: i64 = 2147483647
        self.mark_dirty(layout.Rect {
            x: 0,
            y: 0,
            width: smaller(w, max_ext),
            height: smaller(h, max_ext),
        })
    }

    pub fn take_dirty(self~) -> Option<layout.Rect> {
        if self.empty {
            return Option.None()
        }
        let r = self.rect
        self.clear()
        return Option.Some(r)
    }

    pub fn take_clamped(self~, bounds: layout.Rect) -> Option<layout.Rect> {
        if self.empty {
            return Option.None()
        }
        let r = self.rect
        self.clear()
        layout.intersect(r, bounds) match {
            .ok(clamped) => {
                if clamped.width > 0 && clamped.height > 0 {
                    return Option.Some(clamped)
                }
                return Option.None()
            }
            .err(_) => {
                return Option.None()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ZOrderCache
// ---------------------------------------------------------------------------

pub struct ZEntry {
    pub id: i64;
    pub mount_index: i64;
    pub z_order: i64;
}

fn entry_less(a: ZEntry, b: ZEntry) -> bool {
    if a.z_order != b.z_order {
        return a.z_order < b.z_order
    }
    return a.mount_index < b.mount_index
}

pub struct ZOrderCache {
    entries: Vec<ZEntry>;
    sorted_order: Vec<i64>;
    dirty: bool;
    sort_count: i64;
    next_mount_index: i64;
}

impl ZOrderCache {
    pub fn new() -> ZOrderCache {
        return ZOrderCache {
            entries: Vec.new(),
            sorted_order: Vec.new(),
            dirty: false,
            sort_count: 0,
            next_mount_index: 0,
        }
    }

    pub fn len(self^) -> i64 {
        return self.entries.len()
    }

    pub fn is_empty(self^) -> bool {
        return self.entries.len() == 0
    }

    pub fn is_dirty(self^) -> bool {
        return self.dirty
    }

    pub fn sort_runs(self^) -> i64 {
        return self.sort_count
    }

    fn find_index(self^, id: i64) -> i64 {
        var i: i64 = 0
        let n = self.entries.len()
        while i < n {
            if self.entries.at(i).*.id == id {
                return i
            }
            i += 1
        }
        return -1
    }

    pub fn clear(self~) {
        self.entries.truncate(0)
        self.sorted_order.truncate(0)
        self.dirty = false
    }

    // Registers a widget/node ID with a z-order.
    // Rejects negative IDs (`id < 0`) and duplicate IDs.
    pub fn register(self~, id: i64, z_order: i64) -> bool {
        if id < 0 {
            return false
        }
        if self.find_index(id) >= 0 {
            return false
        }
        let mount_idx = self.next_mount_index
        self.next_mount_index += 1
        self.entries.push(ZEntry {
            id: id,
            mount_index: mount_idx,
            z_order: z_order,
        })
        self.dirty = true
        return true
    }

    pub fn unregister(self~, id: i64) -> bool {
        let idx = self.find_index(id)
        if idx < 0 {
            return false
        }
        let last_idx = self.entries.len() - 1
        if idx != last_idx {
            let last_entry = self.entries.at(last_idx).*
            self.entries.at_mut(idx).* = last_entry
        }
        let _ = self.entries.pop()
        self.dirty = true
        return true
    }

    pub fn set_z_order(self~, id: i64, z_order: i64) -> bool {
        let idx = self.find_index(id)
        if idx < 0 {
            return false
        }
        let cur = self.entries.at(idx).*
        if cur.z_order == z_order {
            return true
        }
        self.entries.at_mut(idx).* = ZEntry {
            id: cur.id,
            mount_index: cur.mount_index,
            z_order: z_order,
        }
        self.dirty = true
        return true
    }

    pub fn ensure_sorted(self~) {
        if !self.dirty {
            return ()
        }
        let n = self.entries.len()
        // In-place Knuth-gap shell sort on the strict total order (z_order, mount_index).
        var gap: i64 = 1
        while gap < n / 3 {
            gap = gap * 3 + 1
        }
        while gap >= 1 {
            var i = gap
            while i < n {
                let key = self.entries.at(i).*
                var j = i
                while j >= gap {
                    let prev = self.entries.at(j - gap).*
                    if entry_less(key, prev) {
                        self.entries.at_mut(j).* = prev
                        j -= gap
                    } else {
                        break
                    }
                }
                self.entries.at_mut(j).* = key
                i += 1
            }
            gap = gap / 3
        }

        self.sorted_order.truncate(0)
        if n > 0 {
            let _ = self.sorted_order.reserve(n)
            var k: i64 = 0
            while k < n {
                self.sorted_order.push(self.entries.at(k).*.id)
                k += 1
            }
        }
        self.dirty = false
        self.sort_count += 1
    }

    pub fn draw_order(self~) -> [i64]^ {
        self.ensure_sorted()
        return self.sorted_order.as_slice()
    }

    // Reverse hit-test traversal without reallocating: rank 0 is the topmost widget ID.
    // Returns -1 when rank is out of range.
    pub fn hit_order_at(self~, rank: i64) -> i64 {
        self.ensure_sorted()
        let n = self.sorted_order.len()
        if rank < 0 || rank >= n {
            return -1
        }
        return self.sorted_order.at(n - 1 - rank).*
    }
}

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

pub struct Theme {
    pub bg: raster.Color;
    pub surface: raster.Color;
    pub surface_alt: raster.Color;
    pub border: raster.Color;
    pub border_focus: raster.Color;
    pub text: raster.Color;
    pub text_muted: raster.Color;
    pub accent: raster.Color;
    pub accent_hover: raster.Color;
    pub danger: raster.Color;
    pub padding: i64;
    pub gap: i64;
    pub radius: i64;
    pub font_scale: i64;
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
        }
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
        }
    }
}

// ---------------------------------------------------------------------------
// Utf8TextBuffer
// ---------------------------------------------------------------------------

fn filter_valid_utf8(src: [u8]^) -> Vec<u8> {
    var out: Vec<u8> = Vec.new()
    let n = src.len()
    if n <= 0 {
        return out
    }
    let _ = out.reserve(n)
    if utf8.is_valid(src) {
        var i: i64 = 0
        while i < n {
            out.push(src[i])
            i += 1
        }
        return out
    }
    var i: i64 = 0
    while i < n {
        let sc = utf8.decode(src, i)
        if sc.status == 1 && sc.next > i && sc.next <= n {
            var k = i
            while k < sc.next {
                out.push(src[k])
                k += 1
            }
            i = sc.next
        } else {
            i += 1
        }
    }
    return out
}

pub struct Utf8TextBuffer {
    bytes: Vec<u8>;
    cursor: i64;
    anchor: i64;
}

impl Utf8TextBuffer {
    pub fn new() -> Utf8TextBuffer {
        return Utf8TextBuffer {
            bytes: Vec.new(),
            cursor: 0,
            anchor: 0,
        }
    }

    pub fn from_bytes(src: [u8]^) -> Utf8TextBuffer {
        let clean = filter_valid_utf8(src)
        let end = clean.len()
        return Utf8TextBuffer {
            bytes: clean,
            cursor: end,
            anchor: end,
        }
    }

    pub fn len_bytes(self^) -> i64 {
        return self.bytes.len()
    }

    pub fn len_chars(self^) -> i64 {
        return font.count_codepoints(self.bytes.as_slice())
    }

    pub fn cursor_byte(self^) -> i64 {
        return self.cursor
    }

    pub fn anchor_byte(self^) -> i64 {
        return self.anchor
    }

    pub fn has_selection(self^) -> bool {
        return self.cursor != self.anchor
    }

    pub fn as_bytes(self^) -> [u8]^ {
        return self.bytes.as_slice()
    }

    fn selection_bounds(self^) -> (i64, i64) {
        if self.cursor <= self.anchor {
            return (self.cursor, self.anchor)
        }
        return (self.anchor, self.cursor)
    }

    fn delete_range(self~, lo: i64, hi: i64) {
        let n = self.bytes.len()
        if lo < 0 || hi <= lo || hi > n {
            return ()
        }
        let removed = hi - lo
        var i = hi
        while i < n {
            let b = self.bytes.at(i).*
            self.bytes.at_mut(i - removed).* = b
            i += 1
        }
        self.bytes.truncate(n - removed)
        self.cursor = lo
        self.anchor = lo
    }

    fn splice_valid_bytes(self~, ins: [u8]^) {
        let ins_len = ins.len()
        if ins_len <= 0 {
            return ()
        }
        let old_len = self.bytes.len()
        let pos = self.cursor
        let new_len = old_len + ins_len
        let _ = self.bytes.reserve(new_len)
        var pad: i64 = 0
        while pad < ins_len {
            self.bytes.push(0u8)
            pad += 1
        }
        // Shift tail [pos..old_len) right by ins_len
        var src_i = old_len - 1
        while src_i >= pos {
            let b = self.bytes.at(src_i).*
            self.bytes.at_mut(src_i + ins_len).* = b
            src_i -= 1
        }
        var k: i64 = 0
        while k < ins_len {
            self.bytes.at_mut(pos + k).* = ins[k]
            k += 1
        }
        self.cursor = pos + ins_len
        self.anchor = self.cursor
    }

    pub fn insert_bytes(self~, s: [u8]^) {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds()
            self.delete_range(lo, hi)
        }
        if s.len() <= 0 {
            return ()
        }
        if utf8.is_valid(s) {
            self.splice_valid_bytes(s)
        } else {
            let clean = filter_valid_utf8(s)
            self.splice_valid_bytes(clean.as_slice())
        }
    }

    pub fn backspace(self~) -> bool {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds()
            self.delete_range(lo, hi)
            return true
        }
        let cur = self.cursor
        if cur <= 0 {
            return false
        }
        let prev = font.prev_utf8_codepoint_start(self.bytes.as_slice(), cur)
        self.delete_range(prev, cur)
        return true
    }

    pub fn delete_forward(self~) -> bool {
        if self.has_selection() {
            let (lo, hi) = self.selection_bounds()
            self.delete_range(lo, hi)
            return true
        }
        let cur = self.cursor
        if cur >= self.bytes.len() {
            return false
        }
        let next = font.next_utf8_codepoint_end(self.bytes.as_slice(), cur)
        self.delete_range(cur, next)
        return true
    }

    pub fn move_left(self~, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let (lo, _) = self.selection_bounds()
            self.cursor = lo
            self.anchor = lo
            return ()
        }
        let next_pos = font.prev_utf8_codepoint_start(self.bytes.as_slice(), self.cursor)
        self.cursor = next_pos
        if !extend_selection {
            self.anchor = self.cursor
        }
    }

    pub fn move_right(self~, extend_selection: bool) {
        if !extend_selection && self.has_selection() {
            let (_, hi) = self.selection_bounds()
            self.cursor = hi
            self.anchor = hi
            return ()
        }
        let next_pos = font.next_utf8_codepoint_end(self.bytes.as_slice(), self.cursor)
        self.cursor = next_pos
        if !extend_selection {
            self.anchor = self.cursor
        }
    }

    pub fn move_home(self~, extend_selection: bool) {
        self.cursor = 0
        if !extend_selection {
            self.anchor = 0
        }
    }

    pub fn move_end(self~, extend_selection: bool) {
        self.cursor = self.bytes.len()
        if !extend_selection {
            self.anchor = self.cursor
        }
    }

    pub fn select_all(self~) {
        self.anchor = 0
        self.cursor = self.bytes.len()
    }

    pub fn clear(self~) {
        self.bytes.truncate(0)
        self.cursor = 0
        self.anchor = 0
    }
}
