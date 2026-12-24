// Data model, deterministic 10,000-item catalog, Widget trait, scope-backed
// chrome widgets (`dyn Widget@w`), and virtualized `Pool<RowWidget<@c>>` viewport.

import std.int;
import std.string;
import std.ui_layout;
import layout;

pub fn dataset_size() -> i64 { return 10000; }
pub fn string_byte_limit() -> i64 { return 128; }

pub struct CatalogItem {
    pub id: i64,
    pub category: i32,
    pub priority: i32,
    pub label: string.String,
}

pub struct Catalog {
    pub items: Vec<CatalogItem>,
}

pub fn make_string(bytes: [u8]^) -> string.String {
    string.from_utf8(bytes, string_byte_limit()) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

pub fn clone_string(src: string.String^) -> string.String {
    string.clone(src, string_byte_limit()) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

pub fn append_query_char(q: string.String~, ch: u8) -> bool {
    if ch < 32u8 || ch > 126u8 {
        return false;
    }
    string.push_scalar(q, i32(ch), string_byte_limit()) match {
        .ok(_) => { return true; }
        .err(_) => { return false; }
    };
}

pub fn pop_query_char(q: string.String~) -> bool {
    let len = string.scalar_len(q);
    if len <= 0 {
        return false;
    }
    string.truncate(q, len - 1) match {
        .ok(_) => { return true; }
        .err(_) => { return false; }
    };
}

pub fn string_eq_bytes(value: string.String^, expected: [u8]^) -> bool {
    let actual = string.as_bytes(value);
    if actual.len() != expected.len() {
        return false;
    }
    var i: i64 = 0;
    while i < actual.len() {
        if actual[i] != expected[i] {
            return false;
        }
        i += 1;
    }
    return true;
}

pub fn build_catalog(count: i64) -> Vec<CatalogItem> {
    var items: Vec<CatalogItem> = Vec.new();
    let _ = items.reserve(count);
    var i: i64 = 0;
    while i < count {
        let cat = i32(i % 4);
        let prio = i32(i % 5);
        var label = string.empty();
        let _ = string.reserve(label~, 24, string_byte_limit());
        let _ = string.append(label~, "item_", string_byte_limit());
        let dec = int.format_i64(i);
        let _ = string.append(label~, dec.bytes[0..dec.len]^, string_byte_limit());
        if cat == 0 {
            let _ = string.append(label~, " [ui]", string_byte_limit());
        } else if cat == 1 {
            let _ = string.append(label~, " [net]", string_byte_limit());
        } else if cat == 2 {
            let _ = string.append(label~, " [io]", string_byte_limit());
        } else {
            let _ = string.append(label~, " [sys]", string_byte_limit());
        }
        items.push(CatalogItem {
            id: i,
            category: cat,
            priority: prio,
            label: label,
        });
        i += 1;
    }
    return items;
}

// Lifecycle counters proving exact-once destruction of every materialized RowWidget.
// Mutated exclusively under `serial @w {}` (and during `w:` teardown after drain),
// requiring zero atomics or locks.
pub struct RowCounters {
    pub created: i64,
    pub destroyed: i64,
}

impl RowCounters {
    pub fn new() -> RowCounters {
        return RowCounters {
            created: 0,
            destroyed: 0,
        };
    }

    pub fn created_count(self^) -> i64 {
        return self.created;
    }

    pub fn destroyed_count(self^) -> i64 {
        return self.destroyed;
    }

    pub fn live_count(self^) -> i64 {
        return self.created - self.destroyed;
    }
}

// Common widget protocol used by both pool-managed RowWidgets and
// scope-allocated `dyn Widget@w` window chrome widgets.
pub trait Widget {
    fn render(self^, bounds: ui_layout.Rect) -> i64 with sync;
    fn hit_test(self^, bounds: ui_layout.Rect, x: i64, y: i64) -> bool with sync;
    fn kind_id(self^) -> i32 with sync;
}

// Materialized virtual-list row managed in `Pool<RowWidget<@c>>`.
// Only visible viewport rows (~16-20 out of 10,000+) exist at any time.
pub struct RowWidget<@c> {
    pub item_index: i64,
    pub match_pos: i64,
    pub selected: bool,
    counters: RowCounters@c,
}

impl<@c> RowWidget<@c> {
    pub fn create(
        item_index: i64,
        match_pos: i64,
        selected: bool,
        counters: RowCounters@c,
    ) -> RowWidget<@c> {
        counters.created += 1;
        return RowWidget {
            item_index: item_index,
            match_pos: match_pos,
            selected: selected,
            counters: counters,
        };
    }
}

impl<@c> Drop for RowWidget<@c> {
    fn drop(self~) {
        self.counters.destroyed += 1;
    }
}

impl<@c> Widget for RowWidget<@c> {
    fn render(self^, bounds: ui_layout.Rect) -> i64 with sync {
        let sel_bit: i64 = if self.selected { 1 } else { 0 };
        return self.item_index * 31 + self.match_pos * 7 + bounds.y + sel_bit;
    }

    fn hit_test(self^, bounds: ui_layout.Rect, x: i64, y: i64) -> bool with sync {
        return ui_layout.contains(bounds, x, y);
    }

    fn kind_id(self^) -> i32 with sync {
        return 3;
    }
}

// Scope-allocated top search bar widget (zero heap allocation via `@w`).
pub struct SearchBarWidget {
    pub query_len: i64,
    pub match_count: i64,
    pub searching: bool,
    pub query_gen: u64,
}

impl Widget for SearchBarWidget {
    fn render(self^, bounds: ui_layout.Rect) -> i64 with sync {
        let busy: i64 = if self.searching { 1 } else { 0 };
        return bounds.width + bounds.height + self.query_len * 13 + self.match_count + busy + i64(self.query_gen);
    }

    fn hit_test(self^, bounds: ui_layout.Rect, x: i64, y: i64) -> bool with sync {
        return ui_layout.contains(bounds, x, y);
    }

    fn kind_id(self^) -> i32 with sync {
        return 1;
    }
}

// Scope-allocated footer status bar widget (zero heap allocation via `@w`).
pub struct StatusBarWidget {
    pub rows_alive: i64,
    pub total_matches: i64,
    pub selected_item: i64,
    pub query_gen: u64,
}

impl Widget for StatusBarWidget {
    fn render(self^, bounds: ui_layout.Rect) -> i64 with sync {
        return bounds.y + self.rows_alive * 17 + self.total_matches + self.selected_item + i64(self.query_gen);
    }

    fn hit_test(self^, bounds: ui_layout.Rect, x: i64, y: i64) -> bool with sync {
        return ui_layout.contains(bounds, x, y);
    }

    fn kind_id(self^) -> i32 with sync {
        return 2;
    }
}

// Entry binding a visible list slot (`match_pos`) to its generational `Key<@p>` in `Pool<RowWidget<@c>>`.
pub struct VisibleSlot<@p> {
    pub match_pos: i64,
    pub item_index: i64,
    pub key: Key<@p>,
}

pub struct SyncStats {
    pub removed: i64,
    pub created: i64,
    pub reused: i64,
    pub stale_check_passed: bool,
}

// Extracts the ~16-20 visible item IDs for `[first_visible, last_visible)` into a small
// owned window buffer so `Viewport.sync` never needs a borrow of the full `matches` vector.
pub fn slice_window(matches: Vec<i64>^, first_visible: i64, last_visible: i64) -> Vec<i64> {
    var out: Vec<i64> = Vec.new();
    if last_visible <= first_visible {
        return out;
    }
    let _ = out.reserve(last_visible - first_visible);
    var pos = first_visible;
    while pos < last_visible && pos < matches.len() {
        out.push(matches.at(pos).*);
        pos += 1;
    }
    return out;
}

// Virtualized list viewport owning `Pool<RowWidget<@c>>` and the ordered visible
// `Key<@self.pool>` slot table. Only visible viewport rows (~16-20 out of 10,000+)
// exist inside `pool` at any point in time.
pub struct Viewport<@c> {
    pub pool: Pool<RowWidget<@c>>,
    pub visible: Vec<VisibleSlot<@self.pool>>,
}

impl<@c> Viewport<@c> {
    pub fn new() -> Viewport<@c> {
        return Viewport {
            pool: Pool.<RowWidget<@c>>.new(),
            visible: Vec.new(),
        };
    }

    pub fn live_rows(self^) -> i64 {
        return i64(self.pool.len());
    }

    // Synchronizes materialized rows in `self.pool` to cover `[first_visible, first_visible + window_items.len())`.
    // Off-screen or superseded rows are removed from `self.pool` (running `Drop` and invalidating
    // their generational keys); overlapping rows that still point to the same `item_index` are
    // kept alive and reused in-place.
    pub fn sync(
        self~,
        window_items: Vec<i64>,
        first_visible: i64,
        selected_match_pos: i64,
        counters: RowCounters@c,
    ) -> SyncStats {
        let last_visible = first_visible + window_items.len();
        var removed: i64 = 0;
        var created: i64 = 0;
        var reused: i64 = 0;
        var stale_ok: bool = true;

        // Phase 1: move existing visible slots out of `self.visible`, retain overlapping slots
        // whose `(match_pos, item_index)` still match, and destroy off-screen/superseded rows.
        var old_visible = replace(self.visible, Vec.new());
        var kept: Vec<VisibleSlot<@self.pool>> = Vec.new();
        let _ = kept.reserve(old_visible.len());
        loop {
            old_visible.pop() match {
                Option.None() => { break; }
                Option.Some(slot) => {
                    let in_range = slot.match_pos >= first_visible && slot.match_pos < last_visible;
                    var still_same = false;
                    if in_range {
                        let offset = slot.match_pos - first_visible;
                        still_same = window_items.at(offset).* == slot.item_index;
                    }
                    if still_same {
                        let is_sel = slot.match_pos == selected_match_pos;
                        upd: {
                            self.pool.get_mut(slot.key) match {
                                Option.Some(rw) => {
                                    rw.selected = is_sel;
                                }
                                Option.None() => {}
                            };
                        }
                        kept.push(slot);
                        reused += 1;
                    } else {
                        rem: {
                            self.pool.remove(slot.key) match {
                                Option.Some(_) => {
                                    removed += 1;
                                }
                                Option.None() => {}
                            };
                        }
                        // Verify generational invalidation immediately after remove.
                        chk: {
                            self.pool.get(slot.key) match {
                                Option.Some(_) => { stale_ok = false; }
                                Option.None() => {}
                            };
                        };
                    }
                }
            };
        }

        // Phase 2: build ordered visible slot list for `[first_visible, last_visible)`,
        // reusing kept keys and materializing newly visible rows into `self.pool`.
        var next_visible: Vec<VisibleSlot<@self.pool>> = Vec.new();
        let desired = window_items.len();
        let _ = next_visible.reserve(desired);
        var offset: i64 = 0;
        while offset < desired {
            let pos = first_visible + offset;
            let item_idx = window_items.at(offset).*;
            var found_existing = false;
            var rest: Vec<VisibleSlot<@self.pool>> = Vec.new();
            let _ = rest.reserve(kept.len());
            loop {
                kept.pop() match {
                    Option.None() => { break; }
                    Option.Some(candidate) => {
                        if !found_existing && candidate.match_pos == pos && candidate.item_index == item_idx {
                            next_visible.push(candidate);
                            found_existing = true;
                        } else {
                            rest.push(candidate);
                        }
                    }
                };
            }
            kept = rest;
            if !found_existing {
                let is_sel = pos == selected_match_pos;
                let key = self.pool.put(RowWidget.create(item_idx, pos, is_sel, counters));
                next_visible.push(VisibleSlot {
                    match_pos: pos,
                    item_index: item_idx,
                    key: key,
                });
                created += 1;
            }
            offset += 1;
        }

        self.visible = next_visible;
        return SyncStats {
            removed: removed,
            created: created,
            reused: reused,
            stale_check_passed: stale_ok,
        };
    }

    // Renders all currently materialized visible RowWidgets in `self.pool`.
    pub fn render_rows(
        self^,
        frame: layout.FrameLayout,
    ) -> i64 with sync {
        var checksum: i64 = 0;
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            let bounds = layout.row_rect(frame^, slot.match_pos);
            rd: {
                self.pool.get(slot.key) match {
                    Option.Some(rw) => {
                        checksum += rw.render(bounds);
                    }
                    Option.None() => {}
                };
            }
            i += 1;
        }
        return checksum;
    }

    // Hit-tests visible materialized rows using `RowWidget.hit_test`.
    // Returns `(match_pos, item_index)` or `(-1, -1)` if no row was hit.
    pub fn hit_test_visible_rows(
        self^,
        frame: layout.FrameLayout,
        x: i64,
        y: i64,
    ) -> (i64, i64) with sync {
        if !ui_layout.contains(frame.list_viewport, x, y) {
            return (-1, -1);
        }
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            let bounds = layout.row_rect(frame^, slot.match_pos);
            var hit = false;
            ht: {
                self.pool.get(slot.key) match {
                    Option.Some(rw) => {
                        hit = rw.hit_test(bounds, x, y);
                    }
                    Option.None() => {}
                };
            }
            if hit {
                return (slot.match_pos, slot.item_index);
            }
            i += 1;
        }
        return (-1, -1);
    }

    // Materializes display rows directly from live `RowWidget`s in `self.pool`.
    pub fn snapshot_visible_rows(
        self^,
        items: Vec<CatalogItem>^,
        frame: layout.FrameLayout,
    ) -> Vec<VisibleRowDisplay> {
        var out: Vec<VisibleRowDisplay> = Vec.new();
        let _ = out.reserve(self.visible.len());
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            snap: {
                self.pool.get(slot.key) match {
                    Option.Some(rw) => {
                        let bounds = layout.row_rect(frame^, rw.match_pos);
                        let label = if rw.item_index >= 0 && rw.item_index < items.len() {
                            clone_string(items.at(rw.item_index).label^);
                        } else {
                            make_string("<invalid>");
                        };
                        out.push(VisibleRowDisplay {
                            match_pos: rw.match_pos,
                            item_index: rw.item_index,
                            selected: rw.selected,
                            bounds: bounds,
                            label: label,
                        });
                    }
                    Option.None() => {}
                };
            }
            i += 1;
        }
        return out;
    }
}

pub struct VisibleRowDisplay {
    pub match_pos: i64,
    pub item_index: i64,
    pub selected: bool,
    pub bounds: ui_layout.Rect,
    pub label: string.String,
}

// Renders scope-allocated window chrome widgets (`Vec<dyn Widget@w>`) with zero heap allocation.
pub fn render_chrome<@w>(chrome: Vec<dyn Widget@w>^, frame: layout.FrameLayout) -> i64 with sync {
    var checksum: i64 = 0;
    if chrome.len() >= 1 {
        checksum += chrome.at(0).*.render(frame.search_bar);
    }
    if chrome.len() >= 2 {
        checksum += chrome.at(1).*.render(frame.footer_bar);
    }
    return checksum;
}
