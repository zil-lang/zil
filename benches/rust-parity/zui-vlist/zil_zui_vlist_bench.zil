// Standalone ZIL 0.10 ZUI Virtual List + Async Search parity benchmark driver.
//
// Implements the exact same specification as `examples/mainline/zui-vlist/` and
// `rust_zui_vlist.rs` in a single self-contained ZIL module for apples-to-apples
// comparison against `rustc -O`:
// - 10,000 generated `CatalogItem`s (`item_0 [ui]`, `item_1 [net]`, `item_2 [io]`, `item_3 [sys]`, ...)
// - Deterministic flex/track layout (`FrameLayout` on `std.ui_layout`)
// - Virtualized bounded `Pool<RowWidget<@c>>` viewport with generational invalidation & Drop counters
// - Zero-heap scope-allocated `Vec<dyn Widget@w>` chrome widgets & `(dyn Fn^)@w` callbacks
// - Chunked async search (`go@scope`, `task.Chan`, `select`, `AtomicI64`, cooperative cancellation)
// - Modes:
//     --smoke      Full scripted interactive verification scenario (default)
//     --bench [N]  Repeatable micro-latency & 10k async search benchmark (default N=50)

import std.env;
import std.int;
import std.io;
import std.string;
import std.task;
import std.time;
import std.ui_layout;

fn dataset_size() -> i64 { return 10000; }
fn string_byte_limit() -> i64 { return 128; }
fn row_height() -> i64 { return 30; }
fn search_bar_height() -> i64 { return 44; }
fn footer_height() -> i64 { return 28; }
fn scrollbar_width() -> i64 { return 14; }
fn status_badge_width() -> i64 { return 180; }
fn layout_gap() -> i64 { return 4; }

// ---------------------------------------------------------------------------
// Deterministic Layout Engine
// ---------------------------------------------------------------------------

struct FrameLayout {
    window: ui_layout.Rect,
    search_bar: ui_layout.Rect,
    query_box: ui_layout.Rect,
    status_badge: ui_layout.Rect,
    body: ui_layout.Rect,
    list_viewport: ui_layout.Rect,
    scrollbar_track: ui_layout.Rect,
    scrollbar_thumb: ui_layout.Rect,
    footer_bar: ui_layout.Rect,
    row_height: i64,
    total_items: i64,
    max_scroll_y: i64,
    clamped_scroll_y: i64,
    first_visible: i64,
    last_visible: i64,
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo { return lo; }
    if value > hi { return hi; }
    return value;
}

fn empty_rect() -> ui_layout.Rect {
    return ui_layout.Rect { x: 0, y: 0, width: 0, height: 0 };
}

fn compute_layout(width: i64, height: i64, scroll_y: i64, total_items: i64) -> FrameLayout!ui_layout.Error {
    let window = ui_layout.Rect { x: 0, y: 0, width: width, height: height };
    let gap = layout_gap();
    let rh = row_height();

    let v_tracks = [
        ui_layout.Track { min: search_bar_height(), max: search_bar_height(), flex: false },
        ui_layout.Track { min: rh, max: 2147483647, flex: true },
        ui_layout.Track { min: footer_height(), max: footer_height(), flex: false },
    ];
    var v_rects = [empty_rect(), empty_rect(), empty_rect()];
    ui_layout.column(window, v_tracks[0..3]^, gap, v_rects[0..3]~)!;

    let search_bar = v_rects[0];
    let body = v_rects[1];
    let footer_bar = v_rects[2];

    let sb_tracks = [
        ui_layout.Track { min: 64, max: 2147483647, flex: true },
        ui_layout.Track { min: status_badge_width(), max: status_badge_width(), flex: false },
    ];
    var sb_rects = [empty_rect(), empty_rect()];
    ui_layout.row(search_bar, sb_tracks[0..2]^, gap, sb_rects[0..2]~)!;
    let query_box = sb_rects[0];
    let status_badge = sb_rects[1];

    let body_tracks = [
        ui_layout.Track { min: 64, max: 2147483647, flex: true },
        ui_layout.Track { min: scrollbar_width(), max: scrollbar_width(), flex: false },
    ];
    var body_rects = [empty_rect(), empty_rect()];
    ui_layout.row(body, body_tracks[0..2]^, gap, body_rects[0..2]~)!;
    let list_viewport = body_rects[0];
    let scrollbar_track = body_rects[1];

    let safe_total = if total_items > 0 { total_items } else { 0 };
    let content_height = safe_total * rh;
    let max_scroll_y = if content_height > list_viewport.height {
        content_height - list_viewport.height;
    } else {
        0;
    };
    let clamped_scroll_y = clamp_i64(scroll_y, 0, max_scroll_y);

    var first_visible: i64 = 0;
    var last_visible: i64 = 0;
    if safe_total > 0 && list_viewport.height > 0 {
        first_visible = clamp_i64(clamped_scroll_y / rh, 0, safe_total);
        let end_px = clamped_scroll_y + list_viewport.height;
        last_visible = clamp_i64((end_px + rh - 1) / rh, first_visible, safe_total);
    }

    var scrollbar_thumb = scrollbar_track;
    if content_height > list_viewport.height && max_scroll_y > 0 && scrollbar_track.height > 0 {
        let raw_h = (scrollbar_track.height * list_viewport.height) / content_height;
        let min_h = if scrollbar_track.height < 24 { scrollbar_track.height } else { 24 };
        let thumb_h = clamp_i64(raw_h, min_h, scrollbar_track.height);
        let travel = scrollbar_track.height - thumb_h;
        let thumb_offset = (travel * clamped_scroll_y) / max_scroll_y;
        scrollbar_thumb = ui_layout.Rect {
            x: scrollbar_track.x,
            y: scrollbar_track.y + thumb_offset,
            width: scrollbar_track.width,
            height: thumb_h,
        };
    }

    return FrameLayout {
        window: window,
        search_bar: search_bar,
        query_box: query_box,
        status_badge: status_badge,
        body: body,
        list_viewport: list_viewport,
        scrollbar_track: scrollbar_track,
        scrollbar_thumb: scrollbar_thumb,
        footer_bar: footer_bar,
        row_height: rh,
        total_items: safe_total,
        max_scroll_y: max_scroll_y,
        clamped_scroll_y: clamped_scroll_y,
        first_visible: first_visible,
        last_visible: last_visible,
    };
}

fn z_fallback() -> FrameLayout {
    compute_layout(800, 560, 0, 0) match {
        .ok(f) => { return f; }
        .err(_) => { loop {} }
    };
}

fn compute_or_fallback(width: i64, height: i64, scroll_y: i64, total: i64) -> FrameLayout {
    let safe_w = if width >= 280 { width } else { 280 };
    let safe_h = if height >= 160 { height } else { 160 };
    compute_layout(safe_w, safe_h, scroll_y, total) match {
        .ok(f) => { return f; }
        .err(_) => { return z_fallback(); }
    };
}

fn row_rect(frame: FrameLayout^, match_pos: i64) -> ui_layout.Rect {
    let row_y = frame.list_viewport.y + match_pos * frame.row_height - frame.clamped_scroll_y;
    return ui_layout.Rect {
        x: frame.list_viewport.x,
        y: row_y,
        width: frame.list_viewport.width,
        height: frame.row_height,
    };
}

fn hit_test_row(frame: FrameLayout^, x: i64, y: i64) -> i64 {
    if !ui_layout.contains(frame.list_viewport, x, y) {
        return -1;
    }
    let rel_y = (y - frame.list_viewport.y) + frame.clamped_scroll_y;
    if rel_y < 0 {
        return -1;
    }
    let pos = rel_y / frame.row_height;
    if pos < frame.first_visible || pos >= frame.last_visible {
        return -1;
    }
    return pos;
}

// ---------------------------------------------------------------------------
// Data Model, Scope Chrome Widgets, and Virtualized Pool<RowWidget<@c>>
// ---------------------------------------------------------------------------

struct CatalogItem {
    id: i64,
    category: i32,
    priority: i32,
    label: string.String,
}

fn make_string(bytes: [u8]^) -> string.String {
    string.from_utf8(bytes, string_byte_limit()) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

fn clone_string(src: string.String^) -> string.String {
    string.clone(src, string_byte_limit()) match {
        .ok(s) => { return s; }
        .err(_) => { return string.empty(); }
    };
}

fn append_query_char(q: string.String~, ch: u8) -> bool {
    if ch < 32u8 || ch > 126u8 {
        return false;
    }
    string.push_scalar(q, i32(ch), string_byte_limit()) match {
        .ok(_) => { return true; }
        .err(_) => { return false; }
    };
}

fn pop_query_char(q: string.String~) -> bool {
    let len = string.scalar_len(q);
    if len <= 0 {
        return false;
    }
    string.truncate(q, len - 1) match {
        .ok(_) => { return true; }
        .err(_) => { return false; }
    };
}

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

fn string_eq_bytes(value: string.String^, expected: [u8]^) -> bool {
    return bytes_eq(string.as_bytes(value), expected);
}

fn build_catalog(count: i64) -> Vec<CatalogItem> {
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

struct RowCounters {
    created: AtomicI64,
    destroyed: AtomicI64,
}

impl RowCounters {
    fn new() -> RowCounters {
        return RowCounters {
            created: AtomicI64.new(0i64),
            destroyed: AtomicI64.new(0i64),
        };
    }

    fn created_count(self^) -> i64 {
        return atomic_load_ordered(self.created^, MemoryOrder.Acquire);
    }

    fn destroyed_count(self^) -> i64 {
        return atomic_load_ordered(self.destroyed^, MemoryOrder.Acquire);
    }
}

trait Widget {
    fn render(self^, bounds: ui_layout.Rect) -> i64 with sync;
    fn hit_test(self^, bounds: ui_layout.Rect, x: i64, y: i64) -> bool with sync;
    fn kind_id(self^) -> i32 with sync;
}

struct RowWidget<@c> {
    item_index: i64,
    match_pos: i64,
    selected: bool,
    counters: RowCounters@c,
}

impl<@c> RowWidget<@c> {
    fn create(
        item_index: i64,
        match_pos: i64,
        selected: bool,
        counters: RowCounters@c,
    ) -> RowWidget<@c> {
        let _ = atomic_fetch_add_ordered(counters.created^, 1i64, MemoryOrder.AcqRel);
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
        let _ = atomic_fetch_add_ordered(self.counters.destroyed^, 1i64, MemoryOrder.AcqRel);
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

struct SearchBarWidget {
    query_len: i64,
    match_count: i64,
    searching: bool,
    query_gen: u64,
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

struct StatusBarWidget {
    rows_alive: i64,
    total_matches: i64,
    selected_item: i64,
    query_gen: u64,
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

struct VisibleSlot<@p> {
    match_pos: i64,
    item_index: i64,
    key: Key<@p>,
}

struct SyncStats {
    removed: i64,
    created: i64,
    reused: i64,
    stale_check_passed: bool,
}

fn empty_sync_stats() -> SyncStats {
    return SyncStats {
        removed: 0,
        created: 0,
        reused: 0,
        stale_check_passed: true,
    };
}

struct VisibleRowDisplay {
    match_pos: i64,
    item_index: i64,
    selected: bool,
    bounds: ui_layout.Rect,
    label: string.String,
}

fn slice_window(matches: Vec<i64>^, first_visible: i64, last_visible: i64) -> Vec<i64> {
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

struct Viewport<@c> {
    pool: Pool<RowWidget<@c>>,
    visible: Vec<VisibleSlot<@self.pool>>,
}

impl<@c> Viewport<@c> {
    fn new() -> Viewport<@c> {
        return Viewport {
            pool: Pool.<RowWidget<@c>>.new(),
            visible: Vec.new(),
        };
    }

    fn live_rows(self^) -> i64 {
        return i64(self.pool.len());
    }

    fn sync(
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

    fn render_rows(self^, frame: FrameLayout) -> i64 with sync {
        var checksum: i64 = 0;
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            let bounds = row_rect(frame^, slot.match_pos);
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

    fn hit_test_visible_rows(self^, frame: FrameLayout, x: i64, y: i64) -> (i64, i64) with sync {
        if !ui_layout.contains(frame.list_viewport, x, y) {
            return (-1, -1);
        }
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            let bounds = row_rect(frame^, slot.match_pos);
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

    fn snapshot_visible_rows(self^, items: Vec<CatalogItem>^, frame: FrameLayout) -> Vec<VisibleRowDisplay> {
        var out: Vec<VisibleRowDisplay> = Vec.new();
        let _ = out.reserve(self.visible.len());
        var i: i64 = 0;
        while i < self.visible.len() {
            let slot = self.visible.at(i).*;
            snap: {
                self.pool.get(slot.key) match {
                    Option.Some(rw) => {
                        let bounds = row_rect(frame^, rw.match_pos);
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

fn render_chrome<@w>(chrome: Vec<dyn Widget@w>^, frame: FrameLayout) -> i64 with sync {
    var checksum: i64 = 0;
    if chrome.len() >= 1 {
        checksum += chrome.at(0).*.render(frame.search_bar);
    }
    if chrome.len() >= 2 {
        checksum += chrome.at(1).*.render(frame.footer_bar);
    }
    return checksum;
}

// ---------------------------------------------------------------------------
// Chunked Async Search Engine
// ---------------------------------------------------------------------------

struct SearchUpdate {
    gen: u64,
    scanned: i64,
    total: i64,
    done: bool,
    matches: Vec<i64>,
}

struct SearchMetrics {
    tasks_started: AtomicI64,
    tasks_finished: AtomicI64,
    tasks_cancelled: AtomicI64,
}

impl SearchMetrics {
    fn new() -> SearchMetrics {
        return SearchMetrics {
            tasks_started: AtomicI64.new(0i64),
            tasks_finished: AtomicI64.new(0i64),
            tasks_cancelled: AtomicI64.new(0i64),
        };
    }

    fn started(self^) -> i64 {
        return atomic_load_ordered(self.tasks_started^, MemoryOrder.Acquire);
    }

    fn finished(self^) -> i64 {
        return atomic_load_ordered(self.tasks_finished^, MemoryOrder.Acquire);
    }

    fn cancelled(self^) -> i64 {
        return atomic_load_ordered(self.tasks_cancelled^, MemoryOrder.Acquire);
    }
}

fn is_all_ascii_digits(bytes: [u8]^) -> bool {
    if bytes.len() == 0 {
        return false;
    }
    var i: i64 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 48u8 || b > 57u8 {
            return false;
        }
        i += 1;
    }
    return true;
}

fn has_item_prefix_digits(label_bytes: [u8]^, digits: [u8]^) -> bool {
    if label_bytes.len() < 5 + digits.len() {
        return false;
    }
    if label_bytes[0] != 105u8 || label_bytes[1] != 116u8 || label_bytes[2] != 101u8 || label_bytes[3] != 109u8 || label_bytes[4] != 95u8 {
        return false;
    }
    var i: i64 = 0;
    while i < digits.len() {
        if label_bytes[5 + i] != digits[i] {
            return false;
        }
        i += 1;
    }
    return true;
}

fn matches_query(item: CatalogItem^, query: string.String^) -> bool {
    if string.is_empty(query) {
        return true;
    }
    let q_bytes = string.as_bytes(query);
    if is_all_ascii_digits(q_bytes) {
        return has_item_prefix_digits(string.as_bytes(item.label^), q_bytes);
    }
    let hay = string.as_str(item.label^);
    let needle = string.as_str(query);
    return string.str_contains(hay, needle);
}

fn should_abort(gen: u64, active_gen: AtomicI64^, shutdown_flag: AtomicI32^) -> bool {
    if is_cancelled() {
        return true;
    }
    if atomic_load_ordered(shutdown_flag, MemoryOrder.Acquire) != 0 {
        return true;
    }
    let cur = u64(atomic_load_ordered(active_gen, MemoryOrder.Acquire));
    return cur != gen;
}

fn run_chunked_search(
    gen: u64,
    query: string.String,
    items: Vec<CatalogItem>^,
    active_gen: AtomicI64^,
    shutdown_flag: AtomicI32^,
    out_chan: task.Chan<SearchUpdate>^,
    metrics: SearchMetrics^,
    chunk_size: i64,
    chunk_delay_ms: u64,
) -> bool {
    let _ = atomic_fetch_add_ordered(metrics.tasks_started^, 1i64, MemoryOrder.AcqRel);
    var aborted: bool = false;
    defer {
        if aborted || is_cancelled() {
            let _ = atomic_fetch_add_ordered(metrics.tasks_cancelled^, 1i64, MemoryOrder.AcqRel);
        }
        let _ = atomic_fetch_add_ordered(metrics.tasks_finished^, 1i64, MemoryOrder.AcqRel);
    }

    let total = items.len();
    let step = if chunk_size > 0 { chunk_size } else { 500 };
    var cursor: i64 = 0;

    while cursor < total {
        if should_abort(gen, active_gen, shutdown_flag) {
            aborted = true;
            return false;
        }

        let end = if cursor + step < total { cursor + step } else { total };
        var batch: Vec<i64> = Vec.new();
        var idx = cursor;
        while idx < end {
            let item = items.at(idx);
            if matches_query(item, query^) {
                batch.push(item.id);
            }
            idx += 1;
        }

        if should_abort(gen, active_gen, shutdown_flag) {
            aborted = true;
            return false;
        }

        let is_done = end == total;
        let delivered = out_chan.send(SearchUpdate {
            gen: gen,
            scanned: end,
            total: total,
            done: is_done,
            matches: batch,
        });
        if !delivered {
            aborted = true;
            return false;
        }

        cursor = end;
        if cursor < total {
            yield_now();
            if chunk_delay_ms > 0u64 {
                task.sleep_ms(chunk_delay_ms);
            }
        }
    }

    return true;
}

fn filter_all_sync(items: Vec<CatalogItem>^, query: string.String^) -> Vec<i64> {
    var out: Vec<i64> = Vec.new();
    let total = items.len();
    if string.is_empty(query) {
        let _ = out.reserve(total);
        var i: i64 = 0;
        while i < total {
            out.push(items.at(i).id);
            i += 1;
        }
        return out;
    }
    var i: i64 = 0;
    while i < total {
        let item = items.at(i);
        if matches_query(item, query) {
            out.push(item.id);
        }
        i += 1;
    }
    return out;
}

// ---------------------------------------------------------------------------
// AppController & Event Loop
// ---------------------------------------------------------------------------

enum UiEvent {
    CharInput(u8),
    Backspace,
    QuerySet(string.String, u64),
    ScrollBy(i64),
    ClickAt(i64, i64),
    Resize(i64, i64),
    SearchBatch(SearchUpdate),
    CloseWindow,
}

struct SelectionLog {
    clicks: Cell<i64>,
    last_match_pos: Cell<i64>,
    last_item_id: Cell<i64>,
    last_checksum: Cell<i64>,
}

impl SelectionLog {
    fn new() -> SelectionLog {
        return SelectionLog {
            clicks: Cell.new(0i64),
            last_match_pos: Cell.new(-1i64),
            last_item_id: Cell.new(-1i64),
            last_checksum: Cell.new(0i64),
        };
    }
}

struct DispatchOutcome {
    event_kind: i32,
    needs_repaint: bool,
    start_search: bool,
    search_gen: u64,
    search_delay_ms: u64,
    should_close: bool,
    sync_stats: SyncStats,
    hit_match_pos: i64,
    hit_item_id: i64,
}

struct RenderSnapshot {
    query: string.String,
    status_text: string.String,
    footer_text: string.String,
    title_text: string.String,
    visible_rows: Vec<VisibleRowDisplay>,
}

fn empty_outcome(query_gen: u64) -> DispatchOutcome {
    return DispatchOutcome {
        event_kind: 0,
        needs_repaint: false,
        start_search: false,
        search_gen: query_gen,
        search_delay_ms: 0u64,
        should_close: false,
        sync_stats: empty_sync_stats(),
        hit_match_pos: -1,
        hit_item_id: -1,
    };
}

fn append_i64(dst: string.String~, value: i64) {
    let dec = int.format_i64(value);
    let _ = string.append(dst, dec.bytes[0..dec.len]^, string_byte_limit());
}

fn format_status_text(searching: bool, match_count: i64) -> string.String {
    if searching {
        return make_string("Searching...");
    }
    var s = string.empty();
    append_i64(s~, match_count);
    let _ = string.append(s~, " matches", string_byte_limit());
    return s;
}

fn format_footer_text(rows_alive: i64, selected_item_id: i64, query_gen: u64) -> string.String {
    var s = make_string("rows=");
    append_i64(s~, rows_alive);
    if selected_item_id >= 0 {
        let _ = string.append(s~, " | selected=item_", string_byte_limit());
        append_i64(s~, selected_item_id);
    } else {
        let _ = string.append(s~, " | selected=none", string_byte_limit());
    }
    let _ = string.append(s~, " | gen=", string_byte_limit());
    append_i64(s~, i64(query_gen));
    return s;
}

fn format_title_text(query: string.String^, searching: bool, match_count: i64) -> string.String {
    var s = make_string("ZIL 0.10 Virtual List - ");
    if string.is_empty(query) {
        let _ = string.append(s~, "All ", string_byte_limit());
        append_i64(s~, match_count);
        let _ = string.append(s~, " Items", string_byte_limit());
        return s;
    }
    let _ = string.append(s~, "\"", string_byte_limit());
    let _ = string.append(s~, string.as_bytes(query), string_byte_limit());
    let _ = string.append(s~, "\" (", string_byte_limit());
    if searching {
        let _ = string.append(s~, "Searching...", string_byte_limit());
    } else {
        append_i64(s~, match_count);
        let _ = string.append(s~, " matches", string_byte_limit());
    }
    let _ = string.append(s~, ")", string_byte_limit());
    return s;
}

fn cancel_active_search<@s>(active: Option<Task<@s, bool>>~) {
    let prev = replace(active.*, Option.None());
    prev match {
        Option.Some(t) => {
            let _ = t.cancel();
        }
        Option.None() => {}
    };
}

struct ChromeSummary {
    query_len: i64,
    match_count: i64,
    searching: bool,
    query_gen: u64,
    rows_alive: i64,
    selected_item_id: i64,
    frame: FrameLayout,
}

struct AppController<@c> {
    width: i64,
    height: i64,
    scroll_y: i64,
    query: string.String,
    query_gen: u64,
    searching: bool,
    closing: bool,
    selected_match_pos: i64,
    selected_item_id: i64,
    stale_discarded: i64,
    stale_ok: bool,
    matches: Vec<i64>,
    frame: FrameLayout,
    viewport: Viewport<@c>,
}

impl<@c> AppController<@c> {
    fn new(items: Vec<CatalogItem>^, width: i64, height: i64) -> AppController<@c> {
        let query = make_string("");
        let matches = filter_all_sync(items, query^);
        let frame = compute_or_fallback(width, height, 0, matches.len());
        return AppController {
            width: frame.window.width,
            height: frame.window.height,
            scroll_y: frame.clamped_scroll_y,
            query: query,
            query_gen: 0u64,
            searching: false,
            closing: false,
            selected_match_pos: -1,
            selected_item_id: -1,
            stale_discarded: 0,
            stale_ok: true,
            matches: matches,
            frame: frame,
            viewport: Viewport.<@c>.new(),
        };
    }

    fn init_viewport(self~, counters: RowCounters@c) {
        let _ = self.sync_viewport(counters);
    }

    fn live_rows(self^) -> i64 {
        return self.viewport.live_rows();
    }

    fn match_count(self^) -> i64 {
        return self.matches.len();
    }

    fn clone_query(self^) -> string.String {
        return clone_string(self.query^);
    }

    fn sync_viewport(self~, counters: RowCounters@c) -> SyncStats {
        let first = self.frame.first_visible;
        let last = self.frame.last_visible;
        let sel = self.selected_match_pos;
        let window = slice_window(self.matches^, first, last);
        let stats = self.viewport.sync(window, first, sel, counters);
        if !stats.stale_check_passed {
            self.stale_ok = false;
        }
        return stats;
    }

    fn begin_new_search(self~, counters: RowCounters@c, delay_ms: u64) -> DispatchOutcome {
        self.query_gen += 1u64;
        self.matches = Vec.new();
        self.scroll_y = 0;
        self.selected_match_pos = -1;
        self.selected_item_id = -1;
        self.searching = true;
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, 0);
        let stats = self.sync_viewport(counters);
        return DispatchOutcome {
            event_kind: 0,
            needs_repaint: true,
            start_search: true,
            search_gen: self.query_gen,
            search_delay_ms: delay_ms,
            should_close: false,
            sync_stats: stats,
            hit_match_pos: -1,
            hit_item_id: -1,
        };
    }

    fn apply_search_update(self~, upd: SearchUpdate, counters: RowCounters@c) -> SyncStats {
        if upd.gen != self.query_gen {
            self.stale_discarded += 1;
        } else {
            var i: i64 = 0;
            while i < upd.matches.len() {
                let id: i64 = upd.matches.at(i).*;
                self.matches.push(id);
                i += 1;
            }
            if upd.done {
                self.searching = false;
            }
        }
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, self.matches.len());
        self.scroll_y = self.frame.clamped_scroll_y;
        return self.sync_viewport(counters);
    }

    fn dispatch(
        self~,
        ev: UiEvent,
        counters: RowCounters@c,
        default_delay_ms: u64,
    ) -> DispatchOutcome {
        ev match {
            UiEvent.CharInput(ch) => {
                if !append_query_char(self.query~, ch) {
                    return empty_outcome(self.query_gen);
                }
                return self.begin_new_search(counters, default_delay_ms);
            }
            UiEvent.Backspace() => {
                if !pop_query_char(self.query~) {
                    return empty_outcome(self.query_gen);
                }
                return self.begin_new_search(counters, default_delay_ms);
            }
            UiEvent.QuerySet(next_q, delay_ms) => {
                self.query = next_q;
                return self.begin_new_search(counters, delay_ms);
            }
            UiEvent.ScrollBy(delta) => {
                self.scroll_y += delta;
                self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, self.matches.len());
                self.scroll_y = self.frame.clamped_scroll_y;
                let stats = self.sync_viewport(counters);
                return DispatchOutcome {
                    event_kind: 1,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0u64,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                };
            }
            UiEvent.Resize(new_w, new_h) => {
                self.width = new_w;
                self.height = new_h;
                self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, self.matches.len());
                self.scroll_y = self.frame.clamped_scroll_y;
                let stats = self.sync_viewport(counters);
                return DispatchOutcome {
                    event_kind: 2,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0u64,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                };
            }
            UiEvent.ClickAt(cx, cy) => {
                let layout_pos = hit_test_row(self.frame^, cx, cy);
                let (hit_pos, hit_item) = self.viewport.hit_test_visible_rows(self.frame, cx, cy);
                if layout_pos >= 0 && hit_pos == layout_pos {
                    self.selected_match_pos = hit_pos;
                    self.selected_item_id = hit_item;
                    let stats = self.sync_viewport(counters);
                    return DispatchOutcome {
                        event_kind: 3,
                        needs_repaint: true,
                        start_search: false,
                        search_gen: self.query_gen,
                        search_delay_ms: 0u64,
                        should_close: false,
                        sync_stats: stats,
                        hit_match_pos: hit_pos,
                        hit_item_id: hit_item,
                    };
                }
                var miss = empty_outcome(self.query_gen);
                miss.event_kind = 3;
                return miss;
            }
            UiEvent.SearchBatch(upd) => {
                let stats = self.apply_search_update(upd, counters);
                return DispatchOutcome {
                    event_kind: 0,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0u64,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                };
            }
            UiEvent.CloseWindow() => {
                self.closing = true;
                return DispatchOutcome {
                    event_kind: 0,
                    needs_repaint: false,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0u64,
                    should_close: true,
                    sync_stats: empty_sync_stats(),
                    hit_match_pos: -1,
                    hit_item_id: -1,
                };
            }
        };
    }

    fn chrome_summary(self^) -> ChromeSummary {
        return ChromeSummary {
            query_len: string.byte_len(self.query^),
            match_count: self.matches.len(),
            searching: self.searching,
            query_gen: self.query_gen,
            rows_alive: self.viewport.live_rows(),
            selected_item_id: self.selected_item_id,
            frame: self.frame,
        };
    }

    fn render_rows_pass(self^) -> i64 with sync {
        return self.viewport.render_rows(self.frame);
    }

    fn render_snapshot(self^, items: Vec<CatalogItem>^) -> RenderSnapshot {
        let rows = self.viewport.snapshot_visible_rows(items, self.frame);
        let alive = self.viewport.live_rows();
        let count = self.matches.len();
        return RenderSnapshot {
            query: clone_string(self.query^),
            status_text: format_status_text(self.searching, count),
            footer_text: format_footer_text(alive, self.selected_item_id, self.query_gen),
            title_text: format_title_text(self.query^, self.searching, count),
            visible_rows: rows,
        };
    }
}

fn sync_chrome<@w>(
    summary: ChromeSummary,
    search_bar: SearchBarWidget@w,
    status_bar: StatusBarWidget@w,
    chrome: Vec<dyn Widget@w>^,
) -> i64 {
    search_bar.query_len = summary.query_len;
    search_bar.match_count = summary.match_count;
    search_bar.searching = summary.searching;
    search_bar.query_gen = summary.query_gen;
    status_bar.rows_alive = summary.rows_alive;
    status_bar.total_matches = summary.match_count;
    status_bar.selected_item = summary.selected_item_id;
    status_bar.query_gen = summary.query_gen;
    return render_chrome(chrome, summary.frame);
}

fn notify_selection_if_hit<@w>(
    outcome: DispatchOutcome,
    on_row_select: (dyn Fn^(i64, i64) -> i64)@w,
) -> i64 {
    if outcome.hit_match_pos >= 0 {
        return on_row_select(outcome.hit_match_pos, outcome.hit_item_id);
    }
    return 0;
}

// ---------------------------------------------------------------------------
// Scripted End-to-End Correctness Scenario (--smoke)
// ---------------------------------------------------------------------------

struct ScenarioReport {
    initial_matches: i64,
    initial_live_rows: i64,
    initial_thumb_y: i64,
    after_scroll_first_visible: i64,
    after_scroll_live_rows: i64,
    after_scroll_destroyed: i64,
    after_scroll_thumb_y: i64,
    after_small_scroll_reused: i64,
    after_small_scroll_created: i64,
    after_small_scroll_removed: i64,
    after_resize_live_rows: i64,
    superseded_search_matches: i64,
    backspace_query_ok: bool,
    backspace_search_matches: i64,
    final_search_query_ok: bool,
    final_search_matches: i64,
    final_search_first_id: i64,
    final_search_second_id: i64,
    final_search_last_id: i64,
    final_search_live_rows: i64,
    snapshot_ok: bool,
    stale_batches_discarded: i64,
    clicked_match_pos: i64,
    clicked_item_id: i64,
    click_callback_count: i64,
    rows_created: i64,
    rows_destroyed: i64,
    tasks_started: i64,
    tasks_finished: i64,
    tasks_cancelled: i64,
    stale_key_checks_ok: bool,
    chrome_render_nonzero: bool,
    chrome_hit_test_ok: bool,
}

enum PollResult {
    FromUi(UiEvent),
    FromSearch(SearchUpdate),
    Closed,
}

fn poll_next_event(
    ui_chan: task.Chan<UiEvent>^,
    search_chan: task.Chan<SearchUpdate>^,
) -> PollResult {
    return select {
        ev = ui_chan.recv() => {
            ev match {
                Option.Some(e) => PollResult.FromUi(e),
                Option.None() => PollResult.Closed(),
            };
        },
        upd = search_chan.recv() => {
            upd match {
                Option.Some(u) => PollResult.FromSearch(u),
                Option.None() => PollResult.Closed(),
            };
        },
    };
}

fn run_scripted_scenario() -> ScenarioReport {
    let items = build_catalog(dataset_size());
    let metrics = SearchMetrics.new();

    var report = ScenarioReport {
        initial_matches: 0,
        initial_live_rows: 0,
        initial_thumb_y: 0,
        after_scroll_first_visible: 0,
        after_scroll_live_rows: 0,
        after_scroll_destroyed: 0,
        after_scroll_thumb_y: 0,
        after_small_scroll_reused: 0,
        after_small_scroll_created: 0,
        after_small_scroll_removed: 0,
        after_resize_live_rows: 0,
        superseded_search_matches: 0,
        backspace_query_ok: false,
        backspace_search_matches: 0,
        final_search_query_ok: false,
        final_search_matches: 0,
        final_search_first_id: -1,
        final_search_second_id: -1,
        final_search_last_id: -1,
        final_search_live_rows: 0,
        snapshot_ok: false,
        stale_batches_discarded: 0,
        clicked_match_pos: -1,
        clicked_item_id: -1,
        click_callback_count: 0,
        rows_created: 0,
        rows_destroyed: 0,
        tasks_started: 0,
        tasks_finished: 0,
        tasks_cancelled: 0,
        stale_key_checks_ok: true,
        chrome_render_nonzero: false,
        chrome_hit_test_ok: false,
    };

    app: {
        let counters = RowCounters.new()@app;

        w: {
            var ctrl = AppController.<@app>.new(items^, 800, 560);
            ctrl.init_viewport(counters);

            let search_bar_w = SearchBarWidget {
                query_len: 0,
                match_count: ctrl.match_count(),
                searching: false,
                query_gen: 0u64,
            }@w;
            let status_bar_w = StatusBarWidget {
                rows_alive: ctrl.live_rows(),
                total_matches: ctrl.match_count(),
                selected_item: -1,
                query_gen: 0u64,
            }@w;
            var chrome = Vec.<dyn Widget@w>.new();
            chrome.push(search_bar_w);
            chrome.push(status_bar_w);

            let sel_log = SelectionLog.new()@w;
            let row_score_fn: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                return pos * 1000 + item_id;
            })@w;
            let on_row_select: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                let score = row_score_fn(pos, item_id);
                sel_log.clicks.set(sel_log.clicks.get() + 1);
                sel_log.last_match_pos.set(pos);
                sel_log.last_item_id.set(item_id);
                sel_log.last_checksum.set(score);
                return score;
            })@w;

            let init_checksum = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();
            let hit_sb = chrome.at(0).*.hit_test(ctrl.frame.search_bar, 20, 12);
            let miss_ft = !chrome.at(1).*.hit_test(ctrl.frame.footer_bar, 20, 12);
            let hit_ft = chrome.at(1).*.hit_test(ctrl.frame.footer_bar, 20, ctrl.frame.footer_bar.y + 8);
            report.initial_matches = ctrl.match_count();
            report.initial_live_rows = ctrl.live_rows();
            report.initial_thumb_y = ctrl.frame.scrollbar_thumb.y;
            report.chrome_render_nonzero = init_checksum != 0;
            report.chrome_hit_test_ok = hit_sb && miss_ft && hit_ft;

            let ui_chan = task.Chan.<UiEvent>.new(32i64);
            let search_chan = task.Chan.<SearchUpdate>.new(64i64);
            let active_gen = AtomicI64.new(0i64);
            let shutdown_flag = AtomicI32.new(0);
            let stage_ready = AtomicI32.new(0);

            let driver_task = go@w {
                let _ = ui_chan.send(UiEvent.ScrollBy(5000));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 1 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.ScrollBy(150));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 2 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.Resize(960, 620));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 3 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.CharInput(52u8));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 4 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.CharInput(50u8));
                var stale_vec: Vec<i64> = Vec.new();
                stale_vec.push(9999);
                let _ = ui_chan.send(UiEvent.SearchBatch(SearchUpdate {
                    gen: 1u64,
                    scanned: 500,
                    total: 10000,
                    done: false,
                    matches: stale_vec,
                }));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 5 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.Backspace());
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 6 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.CharInput(50u8));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 7 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.ClickAt(120, 93));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 8 {
                    yield_now();
                }

                let _ = ui_chan.send(UiEvent.QuerySet(make_string("9"), 10u64));
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 9 {
                    yield_now();
                }
                let _ = ui_chan.send(UiEvent.CloseWindow());
            };

            search_loop: {
                var active_search: Option<Task<@search_loop, bool>> = Option.None();
                var scroll_step: i32 = 0;
                var seen_gen1_chunk: bool = false;
                var seen_gen5_chunk: bool = false;

                loop {
                    let polled = poll_next_event(ui_chan^, search_chan^);
                    var should_close = false;

                    polled match {
                        PollResult.Closed() => {
                            should_close = true;
                        }
                        PollResult.FromSearch(upd) => {
                            if upd.gen == 1u64 && !seen_gen1_chunk {
                                seen_gen1_chunk = true;
                                atomic_store_ordered(stage_ready^, 4, MemoryOrder.Release);
                            }
                            if upd.gen == 5u64 && !seen_gen5_chunk {
                                seen_gen5_chunk = true;
                                atomic_store_ordered(stage_ready^, 9, MemoryOrder.Release);
                            }
                            let _ = ctrl.apply_search_update(upd, counters);
                            let _ = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();

                            if ctrl.query_gen == 2u64 && !ctrl.searching {
                                report.superseded_search_matches = ctrl.match_count();
                                atomic_store_ordered(stage_ready^, 5, MemoryOrder.Release);
                            } else if ctrl.query_gen == 3u64 && !ctrl.searching {
                                report.backspace_query_ok = string_eq_bytes(ctrl.query^, "4");
                                report.backspace_search_matches = ctrl.match_count();
                                atomic_store_ordered(stage_ready^, 6, MemoryOrder.Release);
                            } else if ctrl.query_gen == 4u64 && !ctrl.searching {
                                report.final_search_query_ok = string_eq_bytes(ctrl.query^, "42");
                                report.final_search_matches = ctrl.match_count();
                                if ctrl.matches.len() >= 2 {
                                    report.final_search_first_id = ctrl.matches.at(0).*;
                                    report.final_search_second_id = ctrl.matches.at(1).*;
                                    report.final_search_last_id = ctrl.matches.at(ctrl.matches.len() - 1).*;
                                }
                                report.final_search_live_rows = ctrl.live_rows();
                                let snap = ctrl.render_snapshot(items^);
                                let snap_rows_ok = snap.visible_rows.len() == ctrl.live_rows() &&
                                    snap.visible_rows.len() >= 2 &&
                                    string_eq_bytes(snap.visible_rows.at(0).label^, "item_42 [io]") &&
                                    string_eq_bytes(snap.visible_rows.at(1).label^, "item_420 [ui]") &&
                                    string_eq_bytes(snap.status_text^, "111 matches") &&
                                    string_eq_bytes(snap.query^, "42");
                                report.snapshot_ok = snap_rows_ok;
                                atomic_store_ordered(stage_ready^, 7, MemoryOrder.Release);
                            }
                        }
                        PollResult.FromUi(ev) => {
                            let char_delay: u64 = if ctrl.query_gen == 0u64 { 2u64 } else { 0u64 };
                            let outcome = ctrl.dispatch(ev, counters, char_delay);
                            let _ = notify_selection_if_hit(outcome, on_row_select);
                            let _ = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();

                            if outcome.start_search {
                                atomic_store_ordered(active_gen^, i64(outcome.search_gen), MemoryOrder.Release);
                                cancel_active_search(active_search~);
                                let spawn_gen = outcome.search_gen;
                                let spawn_q = ctrl.clone_query();
                                let spawn_delay = outcome.search_delay_ms;
                                let t = go@search_loop run_chunked_search(
                                    spawn_gen,
                                    spawn_q,
                                    items^,
                                    active_gen^,
                                    shutdown_flag^,
                                    search_chan^,
                                    metrics^,
                                    500,
                                    spawn_delay,
                                );
                                active_search = Option.Some(t);
                            }

                            if outcome.event_kind == 1 {
                                scroll_step += 1;
                                if scroll_step == 1 {
                                    report.after_scroll_first_visible = ctrl.frame.first_visible;
                                    report.after_scroll_live_rows = ctrl.live_rows();
                                    report.after_scroll_destroyed = counters.destroyed_count();
                                    report.after_scroll_thumb_y = ctrl.frame.scrollbar_thumb.y;
                                    atomic_store_ordered(stage_ready^, 1, MemoryOrder.Release);
                                } else if scroll_step == 2 {
                                    report.after_small_scroll_reused = outcome.sync_stats.reused;
                                    report.after_small_scroll_created = outcome.sync_stats.created;
                                    report.after_small_scroll_removed = outcome.sync_stats.removed;
                                    atomic_store_ordered(stage_ready^, 2, MemoryOrder.Release);
                                }
                            } else if outcome.event_kind == 2 {
                                report.after_resize_live_rows = ctrl.live_rows();
                                atomic_store_ordered(stage_ready^, 3, MemoryOrder.Release);
                            } else if outcome.event_kind == 3 {
                                atomic_store_ordered(stage_ready^, 8, MemoryOrder.Release);
                            }

                            if outcome.should_close {
                                should_close = true;
                            }
                        }
                    };

                    if should_close {
                        atomic_store_ordered(shutdown_flag^, 1, MemoryOrder.Release);
                        search_chan.close();
                        ui_chan.close();
                        cancel_active_search(active_search~);
                        break;
                    }
                }
            }

            driver_task.wait();

            report.stale_batches_discarded = ctrl.stale_discarded;
            report.clicked_match_pos = sel_log.last_match_pos.get();
            report.clicked_item_id = sel_log.last_item_id.get();
            report.click_callback_count = sel_log.clicks.get();
            report.stale_key_checks_ok = ctrl.stale_ok;
        }

        report.rows_created = counters.created_count();
        report.rows_destroyed = counters.destroyed_count();
    }

    report.tasks_started = metrics.started();
    report.tasks_finished = metrics.finished();
    report.tasks_cancelled = metrics.cancelled();
    return report;
}

fn verify_smoke_report(r: ScenarioReport^) -> i32 {
    if r.initial_matches != 10000 { return 11; }
    if r.initial_live_rows != 16 { return 12; }
    if !r.chrome_render_nonzero { return 13; }
    if !r.chrome_hit_test_ok { return 14; }
    if r.after_scroll_first_visible != 166 { return 21; }
    if r.after_scroll_live_rows < 16 || r.after_scroll_live_rows > 20 { return 22; }
    if r.after_scroll_destroyed < 16 { return 23; }
    if r.after_scroll_thumb_y <= r.initial_thumb_y { return 27; }
    if r.after_small_scroll_removed != 5 { return 24; }
    if r.after_small_scroll_created != 5 { return 25; }
    if r.after_small_scroll_reused < 11 { return 26; }
    if r.after_resize_live_rows <= 16 || r.after_resize_live_rows > 22 { return 31; }
    if r.superseded_search_matches != 111 { return 40; }
    if !r.backspace_query_ok { return 47; }
    if r.backspace_search_matches != 1111 { return 48; }
    if !r.final_search_query_ok { return 49; }
    if r.final_search_matches != 111 { return 41; }
    if r.final_search_first_id != 42 { return 42; }
    if r.final_search_second_id != 420 { return 43; }
    if r.final_search_last_id != 4299 { return 44; }
    if r.final_search_live_rows < 16 || r.final_search_live_rows > 22 { return 45; }
    if r.stale_batches_discarded < 1 { return 46; }
    if !r.snapshot_ok { return 50; }
    if r.click_callback_count != 1 { return 51; }
    if r.clicked_match_pos != 1 { return 52; }
    if r.clicked_item_id != 420 { return 53; }
    if !r.stale_key_checks_ok { return 61; }
    if r.rows_created < 40 { return 62; }
    if r.rows_created != r.rows_destroyed { return 63; }
    if r.tasks_started != 5 { return 64; }
    if r.tasks_started != r.tasks_finished { return 65; }
    if r.tasks_cancelled < 2 { return 66; }
    return 0;
}

// ---------------------------------------------------------------------------
// Repeatable Micro-Latency & Async Search Throughput Benchmark (--bench N)
// ---------------------------------------------------------------------------

fn print_kv_i64(key: [u8]^, value: i64) {
    let _ = io.print(key);
    let _ = io.print("=");
    let _ = io.println_i64(value);
}

fn print_kv_u64(key: [u8]^, value: u64) {
    let _ = io.print(key);
    let _ = io.print("=");
    let dec = int.format_u64(value);
    let _ = io.println(dec.bytes[0..dec.len]^);
}

fn parse_vmhwm_kb(data: [u8]^) -> i64 {
    let n = data.len();
    var i: i64 = 0;
    while i + 6 < n {
        let at_line_start = i == 0 || data[i - 1] == 10u8;
        if at_line_start &&
            data[i] == 86u8 &&
            data[i + 1] == 109u8 &&
            data[i + 2] == 72u8 &&
            data[i + 3] == 87u8 &&
            data[i + 4] == 77u8 &&
            data[i + 5] == 58u8
        {
            var j = i + 6;
            while j < n && (data[j] == 32u8 || data[j] == 9u8) {
                j += 1;
            }
            var val: i64 = 0;
            while j < n && data[j] >= 48u8 && data[j] <= 57u8 {
                val = val * 10 + i64(i32(data[j]) - 48);
                j += 1;
            }
            return val;
        }
        i += 1;
    }
    return 0;
}

fn read_peak_rss_kb() -> i64 {
    io.open_read("/proc/self/status") match {
        .err(_) => { return 0; }
        .ok(f) => {
            io.read_to_end(f^, 8192) match {
                .err(_) => { return 0; }
                .ok(buf) => { return parse_vmhwm_kb(buf.as_slice()); }
            };
        }
    };
}

fn sift_down_u64(xs: [u64]~, start: i64, end: i64) {
    var root = start;
    loop {
        let left = root * 2 + 1;
        if left >= end {
            break;
        }
        var swap_idx = root;
        if xs[swap_idx] < xs[left] {
            swap_idx = left;
        }
        let right = left + 1;
        if right < end && xs[swap_idx] < xs[right] {
            swap_idx = right;
        }
        if swap_idx == root {
            break;
        }
        let tmp = xs[root];
        xs[root] = xs[swap_idx];
        xs[swap_idx] = tmp;
        root = swap_idx;
    }
}

fn sort_u64_slice(xs: [u64]~) {
    let n = xs.len();
    if n <= 1 {
        return;
    }
    var start = (n - 2) / 2;
    loop {
        sift_down_u64(xs, start, n);
        if start == 0 {
            break;
        }
        start -= 1;
    }
    var end = n - 1;
    while end > 0 {
        let tmp = xs[end];
        xs[end] = xs[0];
        xs[0] = tmp;
        sift_down_u64(xs, 0, end);
        end -= 1;
    }
}

fn percentile_u64(sorted: [u64]^, pct: i64) -> u64 {
    let n = sorted.len();
    if n <= 0 {
        return 0u64;
    }
    let idx = ((n - 1) * pct) / 100;
    return sorted[idx];
}

fn run_benchmark(rounds: i64) -> i32 {
    let total_start = time.monotonic_ns();
    let items = build_catalog(dataset_size());
    let metrics = SearchMetrics.new();

    var checksum: i64 = 0;
    var scroll_ops: i64 = 0;
    var scroll_ns: u64 = 0u64;
    var search_ns: u64 = 0u64;
    var input_to_paint_p50_ns: u64 = 0u64;
    var input_to_paint_p95_ns: u64 = 0u64;
    var stale_ok: bool = true;
    var rows_created: i64 = 0;
    var rows_destroyed: i64 = 0;

    app: {
        let counters = RowCounters.new()@app;

        w: {
            var ctrl = AppController.<@app>.new(items^, 800, 560);
            ctrl.init_viewport(counters);

            let search_bar_w = SearchBarWidget {
                query_len: 0,
                match_count: ctrl.match_count(),
                searching: false,
                query_gen: 0u64,
            }@w;
            let status_bar_w = StatusBarWidget {
                rows_alive: ctrl.live_rows(),
                total_matches: ctrl.match_count(),
                selected_item: -1,
                query_gen: 0u64,
            }@w;
            var chrome = Vec.<dyn Widget@w>.new();
            chrome.push(search_bar_w);
            chrome.push(status_bar_w);

            let sel_log = SelectionLog.new()@w;
            let on_row_select: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                let score = pos * 1000 + item_id;
                sel_log.clicks.set(sel_log.clicks.get() + 1);
                sel_log.last_match_pos.set(pos);
                sel_log.last_item_id.set(item_id);
                sel_log.last_checksum.set(score);
                return score;
            })@w;

            // Phase A: Scroll + Resize + Viewport Sync + Render + Hit-Test (20 ops/round)
            let scroll_deltas = [5000, 150, 150, -300, 90000, -45000, 120, -50120];
            let resize_ws = [960, 640, 1280, 800];
            let resize_hs = [620, 400, 720, 560];
            let click_ys = [93, 123, 153, 183, 213, 243, 273, 303];

            var event_latencies_ns: Vec<u64> = Vec.new();
            let _ = event_latencies_ns.reserve(rounds * 20);

            let t_scroll_start = time.monotonic_ns();
            var r: i64 = 0;
            while r < rounds {
                var si: i64 = 0;
                while si < 8 {
                    let ev_t0 = time.monotonic_ns();
                    let _ = ctrl.dispatch(UiEvent.ScrollBy(scroll_deltas[si]), counters, 0u64);
                    checksum += sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();
                    let ev_dt = time.monotonic_ns() - ev_t0;
                    event_latencies_ns.push(ev_dt);
                    scroll_ops += 1;
                    si += 1;
                }
                var ri: i64 = 0;
                while ri < 4 {
                    let ev_t0 = time.monotonic_ns();
                    let _ = ctrl.dispatch(UiEvent.Resize(resize_ws[ri], resize_hs[ri]), counters, 0u64);
                    checksum += sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();
                    let ev_dt = time.monotonic_ns() - ev_t0;
                    event_latencies_ns.push(ev_dt);
                    scroll_ops += 1;
                    ri += 1;
                }
                var ci: i64 = 0;
                while ci < 8 {
                    let ev_t0 = time.monotonic_ns();
                    let outcome = ctrl.dispatch(UiEvent.ClickAt(120, click_ys[ci]), counters, 0u64);
                    checksum += notify_selection_if_hit(outcome, on_row_select);
                    checksum += sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();
                    let ev_dt = time.monotonic_ns() - ev_t0;
                    event_latencies_ns.push(ev_dt);
                    scroll_ops += 1;
                    ci += 1;
                }
                r += 1;
            }
            scroll_ns = time.monotonic_ns() - t_scroll_start;
            sort_u64_slice(event_latencies_ns.as_mut_slice());
            input_to_paint_p50_ns = percentile_u64(event_latencies_ns.as_slice(), 50);
            input_to_paint_p95_ns = percentile_u64(event_latencies_ns.as_slice(), 95);

            // Phase B: Full 10,000-item chunked async search (no artificial sleep)
            let active_gen = AtomicI64.new(0i64);
            let shutdown_flag = AtomicI32.new(0);

            let t_search_start = time.monotonic_ns();
            var sr: i64 = 0;
            while sr < rounds {
                let kind = sr % 4;
                var q = make_string("42");
                var expected_matches: i64 = 111;
                if kind == 1 {
                    q = make_string("4");
                    expected_matches = 1111;
                } else if kind == 2 {
                    q = make_string("[io]");
                    expected_matches = 2500;
                } else if kind == 3 {
                    q = make_string("77");
                    expected_matches = 111;
                }

                let outcome = ctrl.dispatch(UiEvent.QuerySet(q, 0u64), counters, 0u64);
                atomic_store_ordered(active_gen^, i64(outcome.search_gen), MemoryOrder.Release);

                bench_search: {
                    let search_chan = task.Chan.<SearchUpdate>.new(64i64);
                    let spawn_gen = outcome.search_gen;
                    let spawn_q = ctrl.clone_query();
                    let t = go@bench_search run_chunked_search(
                        spawn_gen,
                        spawn_q,
                        items^,
                        active_gen^,
                        shutdown_flag^,
                        search_chan^,
                        metrics^,
                        500,
                        0u64,
                    );

                    loop {
                        search_chan.recv() match {
                            Option.None() => { break; }
                            Option.Some(upd) => {
                                let done = upd.done;
                                let _ = ctrl.apply_search_update(upd, counters);
                                if done {
                                    break;
                                }
                            }
                        };
                    }
                    let _ = t.wait();
                }

                if ctrl.match_count() != expected_matches {
                    return 71;
                }
                checksum += sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass();
                sr += 1;
            }
            search_ns = time.monotonic_ns() - t_search_start;
            stale_ok = ctrl.stale_ok;
        }

        rows_created = counters.created_count();
        rows_destroyed = counters.destroyed_count();
    }

    let elapsed_us = (time.monotonic_ns() - total_start) / 1000u64;
    let tasks_started = metrics.started();
    let tasks_finished = metrics.finished();
    let tasks_cancelled = metrics.cancelled();
    let peak_rss_kb = read_peak_rss_kb();

    if !stale_ok { return 72; }
    if rows_created != rows_destroyed { return 73; }
    if tasks_started != rounds || tasks_started != tasks_finished { return 74; }

    let scroll_sync_ns_per_op: u64 = if scroll_ops > 0 { scroll_ns / u64(scroll_ops) } else { 0u64 };
    let search_10k_us: u64 = if rounds > 0 { (search_ns / 1000u64) / u64(rounds) } else { 0u64 };

    let _ = io.println("mode=bench");
    let _ = io.println("status=ok");
    print_kv_i64("rounds", rounds);
    print_kv_i64("ops", scroll_ops);
    print_kv_i64("scroll_ops", scroll_ops);
    print_kv_u64("elapsed_us", elapsed_us);
    print_kv_u64("scroll_sync_ns_per_op", scroll_sync_ns_per_op);
    print_kv_u64("input_to_paint_p50_ns", input_to_paint_p50_ns);
    print_kv_u64("input_to_paint_p95_ns", input_to_paint_p95_ns);
    print_kv_u64("search_10k_us", search_10k_us);
    print_kv_i64("peak_rss_kb", peak_rss_kb);
    print_kv_i64("rows_created", rows_created);
    print_kv_i64("rows_destroyed", rows_destroyed);
    print_kv_i64("tasks_started", tasks_started);
    print_kv_i64("tasks_finished", tasks_finished);
    print_kv_i64("tasks_cancelled", tasks_cancelled);
    print_kv_i64("checksum", checksum);
    return 0;
}

fn main() -> i32 {
    let argc = env.arg_count();
    if argc >= 2 {
        env.arg(1) match {
            Option.Some(arg1) => {
                if bytes_eq(arg1.as_slice(), "--bench") {
                    var rounds: i64 = 50;
                    if argc >= 3 {
                        env.arg(2) match {
                            Option.Some(arg2) => {
                                int.parse_i64(arg2.as_slice()) match {
                                    .ok(v) => {
                                        if v > 0 { rounds = v; }
                                    }
                                    .err(_) => {}
                                };
                            }
                            Option.None() => {}
                        };
                    }
                    return run_benchmark(rounds);
                }
            }
            Option.None() => {}
        };
    }

    let start = time.monotonic_ns();
    let report = run_scripted_scenario();
    let elapsed_us = (time.monotonic_ns() - start) / 1000u64;
    let code = verify_smoke_report(report^);
    if code != 0 {
        return code;
    }
    let peak_rss_kb = read_peak_rss_kb();
    let _ = io.println("mode=smoke");
    let _ = io.println("status=ok");
    print_kv_u64("elapsed_us", elapsed_us);
    print_kv_i64("peak_rss_kb", peak_rss_kb);
    print_kv_i64("rows_created", report.rows_created);
    print_kv_i64("rows_destroyed", report.rows_destroyed);
    print_kv_i64("tasks_started", report.tasks_started);
    print_kv_i64("tasks_finished", report.tasks_finished);
    print_kv_i64("tasks_cancelled", report.tasks_cancelled);
    print_kv_i64("stale_batches_discarded", report.stale_batches_discarded);
    return 0;
}
