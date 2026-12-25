// Unified ZUI Virtual List AppController & typed UI event loop shared by BOTH
// the headless CI driver (`main.zil`) and the Win32 GDI host (`win32_host.zil`).
//
// Owns:
// - Multi-character query buffer (`CharInput(u8)`, `Backspace`, `QuerySet`)
// - Real `Viewport<@c>` backed by `Pool<RowWidget<@c>>` + `Vec<VisibleSlot<@self.pool>>`
// - Direct chunked async search inside `serial @w {}` via `(dyn Fn^)@w` callbacks
//   (monotonic `query_gen` superseding & stale-batch rejection with zero channels,
//   zero atomics, and zero `Cell` wrappers)
// - Shared `UiEvent` dispatch (`ClickAt` -> `layout.hit_test_row` + `Viewport.hit_test_visible_rows`
//   + `(dyn Fn^)@w` row selection callback, `ScrollBy`, `Resize`, `CloseWindow`)
// - Real `render_snapshot` directly materializing visible rows from `Viewport<@c>`

import std.int;
import std.string;
import layout;
import model;
import search;

pub enum UiEvent {
    CharInput(u8),
    Backspace,
    QuerySet(string.String, u64),
    ScrollBy(i64),
    ClickAt(i64, i64),
    Resize(i64, i64),
    CloseWindow,
}

// Plain `@w`-resident selection log mutated directly by `(dyn Fn^)@w` callbacks
// inside `serial @w {}` — zero `Cell`, zero `RefCell`, zero `Mutex`.
pub struct SelectionLog {
    pub clicks: i64,
    pub last_match_pos: i64,
    pub last_item_id: i64,
    pub last_checksum: i64,
}

impl SelectionLog {
    pub fn new() -> SelectionLog {
        return SelectionLog {
            clicks: 0,
            last_match_pos: -1,
            last_item_id: -1,
            last_checksum: 0,
        };
    }
}

pub struct DispatchOutcome {
    pub event_kind: i32,
    pub needs_repaint: bool,
    pub start_search: bool,
    pub search_gen: u64,
    pub search_delay_ms: u64,
    pub should_close: bool,
    pub sync_stats: model.SyncStats,
    pub hit_match_pos: i64,
    pub hit_item_id: i64,
}

pub struct RenderSnapshot {
    pub query: string.String,
    pub status_text: string.String,
    pub footer_text: string.String,
    pub title_text: string.String,
    pub frame: layout.FrameLayout,
    pub searching: bool,
    pub match_count: i64,
    pub rows_alive: i64,
    pub selected_match_pos: i64,
    pub selected_item_id: i64,
    pub query_gen: u64,
    pub visible_rows: Vec<model.VisibleRowDisplay>,
}

fn empty_sync_stats() -> model.SyncStats {
    return model.SyncStats {
        removed: 0,
        created: 0,
        reused: 0,
        stale_check_passed: true,
    };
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

fn z_fallback() -> layout.FrameLayout {
    layout.compute(800, 560, 0, 0) match {
        .ok(f) => { return f; }
        .err(_) => {
            // 800x560 is always valid.
            loop {}
        }
    };
}

fn compute_or_fallback(width: i64, height: i64, scroll_y: i64, total: i64) -> layout.FrameLayout {
    let safe_w = if width >= 280 { width } else { 280 };
    let safe_h = if height >= 160 { height } else { 160 };
    layout.compute(safe_w, safe_h, scroll_y, total) match {
        .ok(f) => { return f; }
        .err(_) => { return z_fallback(); }
    };
}

fn append_i64(dst: string.String~, value: i64) {
    let dec = int.format_i64(value);
    let _ = string.append(dst, dec.bytes[0..dec.len]^, model.string_byte_limit());
}

fn format_status_text(searching: bool, match_count: i64) -> string.String {
    if searching {
        return model.make_string("Searching...");
    }
    var s = string.empty();
    append_i64(s~, match_count);
    let _ = string.append(s~, " matches", model.string_byte_limit());
    return s;
}

fn format_footer_text(rows_alive: i64, selected_item_id: i64, query_gen: u64) -> string.String {
    var s = model.make_string("rows=");
    append_i64(s~, rows_alive);
    if selected_item_id >= 0 {
        let _ = string.append(s~, " | selected=item_", model.string_byte_limit());
        append_i64(s~, selected_item_id);
    } else {
        let _ = string.append(s~, " | selected=none", model.string_byte_limit());
    }
    let _ = string.append(s~, " | gen=", model.string_byte_limit());
    append_i64(s~, i64(query_gen));
    return s;
}

fn format_title_text(query: string.String^, searching: bool, match_count: i64) -> string.String {
    var s = model.make_string("ZIL 0.10 Virtual List - ");
    if string.is_empty(query) {
        let _ = string.append(s~, "All ", model.string_byte_limit());
        append_i64(s~, match_count);
        let _ = string.append(s~, " Items", model.string_byte_limit());
        return s;
    }
    let _ = string.append(s~, "\"", model.string_byte_limit());
    let _ = string.append(s~, string.as_bytes(query), model.string_byte_limit());
    let _ = string.append(s~, "\" (", model.string_byte_limit());
    if searching {
        let _ = string.append(s~, "Searching...", model.string_byte_limit());
    } else {
        append_i64(s~, match_count);
        let _ = string.append(s~, " matches", model.string_byte_limit());
    }
    let _ = string.append(s~, ")", model.string_byte_limit());
    return s;
}

pub fn cancel_active_search<@s>(active: Option<Task<@s, bool>>~) {
    let prev = replace(active.*, Option.None());
    prev match {
        Option.Some(t) => {
            let _ = t.cancel();
        }
        Option.None() => {}
    };
}

// Single authoritative application controller shared by headless `main.zil` and
// interactive `win32_host.zil`. Allocated on `@w` and mutated inside `serial @w {}`.
pub struct AppController<@c> {
    pub width: i64,
    pub height: i64,
    pub scroll_y: i64,
    pub query: string.String,
    pub query_gen: u64,
    pub searching: bool,
    pub closing: bool,
    pub selected_match_pos: i64,
    pub selected_item_id: i64,
    pub stale_discarded: i64,
    pub stale_ok: bool,
    pub matches: Vec<i64>,
    pub frame: layout.FrameLayout,
    pub viewport: model.Viewport<@c>,
}

impl<@c> AppController<@c> {
    pub fn new(
        items: Vec<model.CatalogItem>^,
        width: i64,
        height: i64,
    ) -> AppController<@c> {
        let query = model.make_string("");
        let matches = search.filter_all_sync(items, query^);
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
            viewport: model.Viewport::<@c>.new(),
        };
    }

    // Populates initial visible viewport rows in-place after AppController is anchored.
    pub fn init_viewport(self~, counters: model.RowCounters@c) {
        let _ = self.sync_viewport(counters);
    }

    pub fn live_rows(self^) -> i64 {
        return self.viewport.live_rows();
    }

    pub fn match_count(self^) -> i64 {
        return self.matches.len();
    }

    pub fn clone_query(self^) -> string.String {
        return model.clone_string(self.query^);
    }

    pub fn is_gen_active(self^, gen: u64) -> bool with sync {
        return !self.closing && self.query_gen == gen;
    }

    fn sync_viewport(self~, counters: model.RowCounters@c) -> model.SyncStats {
        let first = self.frame.first_visible;
        let last = self.frame.last_visible;
        let sel = self.selected_match_pos;
        let window = model.slice_window(self.matches^, first, last);
        let stats = self.viewport.sync(window, first, sel, counters);
        if !stats.stale_check_passed {
            self.stale_ok = false;
        }
        return stats;
    }

    fn begin_new_search(self~, counters: model.RowCounters@c, delay_ms: u64) -> DispatchOutcome {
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

    // Applies a chunk directly inside `serial @w {}` or discards stale/closed generations.
    pub fn apply_search_update(
        self~,
        gen: u64,
        batch: Vec<i64>,
        done: bool,
        counters: model.RowCounters@c,
    ) -> bool {
        if self.closing || gen != self.query_gen {
            self.stale_discarded += 1;
            return false;
        }
        var i: i64 = 0;
        while i < batch.len() {
            let id: i64 = batch.at(i).*;
            self.matches.push(id);
            i += 1;
        }
        if done {
            self.searching = false;
        }
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, self.matches.len());
        self.scroll_y = self.frame.clamped_scroll_y;
        let _ = self.sync_viewport(counters);
        return true;
    }

    pub fn dispatch(
        self~,
        ev: UiEvent,
        counters: model.RowCounters@c,
        default_delay_ms: u64,
    ) -> DispatchOutcome {
        ev match {
            UiEvent.CharInput(ch) => {
                if !model.append_query_char(self.query~, ch) {
                    return empty_outcome(self.query_gen);
                }
                return self.begin_new_search(counters, default_delay_ms);
            }
            UiEvent.Backspace() => {
                if !model.pop_query_char(self.query~) {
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
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len(),
                );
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
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len(),
                );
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
                let layout_pos = layout.hit_test_row(self.frame^, cx, cy);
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

    pub fn chrome_summary(self^) -> ChromeSummary {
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

    pub fn render_rows_pass(self^) -> i64 with sync {
        return self.viewport.render_rows(self.frame);
    }

    // Builds an immutable display snapshot directly from the live `Viewport<@c>` pool.
    pub fn render_snapshot(self^, items: Vec<model.CatalogItem>^) -> RenderSnapshot {
        let rows = self.viewport.snapshot_visible_rows(items, self.frame);
        let alive = self.viewport.live_rows();
        let count = self.matches.len();
        return RenderSnapshot {
            query: model.clone_string(self.query^),
            status_text: format_status_text(self.searching, count),
            footer_text: format_footer_text(alive, self.selected_item_id, self.query_gen),
            title_text: format_title_text(self.query^, self.searching, count),
            frame: self.frame,
            searching: self.searching,
            match_count: count,
            rows_alive: alive,
            selected_match_pos: self.selected_match_pos,
            selected_item_id: self.selected_item_id,
            query_gen: self.query_gen,
            visible_rows: rows,
        };
    }

    // Returns the client-area center `(x, y)` of the `visible_offset`-th currently visible row.
    pub fn row_click_center(self^, visible_offset: i64) -> (i64, i64) {
        let pos = self.frame.first_visible + visible_offset;
        let rr = layout.row_rect(self.frame^, pos);
        return (rr.x + 24, rr.y + rr.height / 2);
    }
}

pub struct ChromeSummary {
    pub query_len: i64,
    pub match_count: i64,
    pub searching: bool,
    pub query_gen: u64,
    pub rows_alive: i64,
    pub selected_item_id: i64,
    pub frame: layout.FrameLayout,
}

// Scope-resident chrome widget collection (`Vec<dyn Widget@w>`) shared across
// UI dispatch and `serial @w {}` search callbacks with zero heap per widget.
pub struct ChromeStrip<@w> {
    pub search_bar: model.SearchBarWidget@w,
    pub status_bar: model.StatusBarWidget@w,
    pub widgets: Vec<dyn model.Widget@w>,
}

// Updates scope-allocated chrome widgets from a Copy summary and renders them.
pub fn sync_chrome<@w>(
    summary: ChromeSummary,
    chrome: ChromeStrip<@w>@w,
) -> i64 with sync {
    chrome.search_bar.query_len = summary.query_len;
    chrome.search_bar.match_count = summary.match_count;
    chrome.search_bar.searching = summary.searching;
    chrome.search_bar.query_gen = summary.query_gen;
    chrome.status_bar.rows_alive = summary.rows_alive;
    chrome.status_bar.total_matches = summary.match_count;
    chrome.status_bar.selected_item = summary.selected_item_id;
    chrome.status_bar.query_gen = summary.query_gen;
    return model.render_chrome(chrome.widgets^, summary.frame);
}

// Refreshes scope-allocated chrome widgets and renders visible rows in one pass.
pub fn refresh_view<@a, @w>(
    ctrl: AppController<@a>@w,
    chrome: ChromeStrip<@w>@w,
) -> i64 {
    return sync_chrome(ctrl.chrome_summary(), chrome) + ctrl.render_rows_pass();
}

// Applies an async search chunk to `ctrl@w` and refreshes chrome + visible rows in one
// `serial @w {}` segment (shared by both headless `main.zil` and `win32_host.zil`).
pub fn apply_search_chunk<@a, @w>(
    ctrl: AppController<@a>@w,
    gen: u64,
    batch: Vec<i64>,
    done: bool,
    counters: model.RowCounters@a,
    chrome: ChromeStrip<@w>@w,
) -> bool {
    let applied = ctrl.apply_search_update(gen, batch, done, counters);
    if applied {
        let _ = refresh_view(ctrl, chrome);
    }
    return applied;
}

// Fires the scope-allocated `(dyn Fn^)@w` row-selection callback when a ClickAt hit a visible row.
pub fn notify_selection_if_hit<@w>(
    outcome: DispatchOutcome,
    on_row_select: (dyn Fn^(i64, i64) -> i64)@w,
) {
    if outcome.hit_match_pos >= 0 {
        let _ = on_row_select(outcome.hit_match_pos, outcome.hit_item_id);
    }
}

pub struct ScenarioReport {
    pub initial_matches: i64,
    pub initial_live_rows: i64,
    pub initial_thumb_y: i64,
    pub after_scroll_first_visible: i64,
    pub after_scroll_live_rows: i64,
    pub after_scroll_destroyed: i64,
    pub after_scroll_thumb_y: i64,
    pub after_small_scroll_reused: i64,
    pub after_small_scroll_created: i64,
    pub after_small_scroll_removed: i64,
    pub after_resize_live_rows: i64,
    pub superseded_search_matches: i64,
    pub backspace_query_ok: bool,
    pub backspace_search_matches: i64,
    pub final_search_query_ok: bool,
    pub final_search_matches: i64,
    pub final_search_first_id: i64,
    pub final_search_second_id: i64,
    pub final_search_last_id: i64,
    pub final_search_live_rows: i64,
    pub snapshot_ok: bool,
    pub stale_batches_discarded: i64,
    pub clicked_match_pos: i64,
    pub clicked_item_id: i64,
    pub click_callback_count: i64,
    pub rows_created: i64,
    pub rows_destroyed: i64,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
    pub stale_key_checks_ok: bool,
    pub chrome_render_nonzero: bool,
    pub chrome_hit_test_ok: bool,
}

struct ChunkTracker {
    pub gen1: i64,
    pub gen5: i64,
}

// Runs the full scripted end-to-end headless scenario driving `AppController` under `serial @w {}`:
//   1. Initial 10,000-item render (only visible viewport rows materialized)
//   2. Scroll down 5,000px + small 150px incremental scroll (recycling & stale keys)
//   3. Window resize (960x620)
//   4. Multi-char typing:
//        a. `CharInput('4')` (slow chunk delay -> mid-flight)
//        b. mid-flight `CharInput('2')` -> `"42"` supersedes `"4"` -> exact 111 matches
//           + explicit stale gen=1 batch rejection
//        c. `Backspace` -> restores `"4"` -> exact 1,111 matches
//        d. `CharInput('2')` -> `"42"` -> exact 111 matches `[42, 420, ..., 4299]`
//           + `render_snapshot` verification (`"item_42 [io]"`, `"item_420 [ui]"`, `"111 matches"`)
//   5. `ClickAt` row 1 (`item_420`) through `layout.hit_test_row` + `RowWidget.hit_test` + `(dyn Fn^)@w`
//   6. Start slow `"9"` search (`QuerySet("9", 10ms)`) and fire `CloseWindow` mid-flight,
//      then assert exact `rows_created == rows_destroyed` and `tasks_started == tasks_finished`.
pub fn run_scripted_scenario() -> ScenarioReport {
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
        // Outer `app` scope holds the immutable `Catalog` and `RowCounters` so `RowCounters`
        // outlives window scope `w` and observes every RowWidget Drop during teardown.
        let catalog = model.Catalog {
            items: model.build_catalog(model.dataset_size()),
        }@app;
        let counters = model.RowCounters.new()@app;

        w: {
            let ctrl = AppController::<@app>.new(catalog.items^, 800, 560)@w;
            ctrl.init_viewport(counters);
            let metrics = search.SearchMetrics.new()@w;

            // Scope-allocated chrome widgets (`dyn Widget@w`, zero heap per widget).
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
            let chrome = ChromeStrip {
                search_bar: search_bar_w,
                status_bar: status_bar_w,
                widgets: chrome_widgets,
            }@w;

            // Scope-allocated selection log, chunk counters, and `(dyn Fn^)@w` callbacks
            // (zero heap, zero interior-mutability wrappers, zero atomics).
            let sel_log = SelectionLog.new()@w;
            let chunks = ChunkTracker { gen1: 0, gen5: 0 }@w;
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
                if gen == 1u64 {
                    chunks.gen1 += 1;
                }
                if gen == 5u64 {
                    chunks.gen5 += 1;
                }
                return apply_search_chunk(ctrl, gen, batch, done, counters, chrome);
            })@w;
            let init_checksum = refresh_view(ctrl, chrome);
            let hit_sb = chrome.widgets.at(0).*.hit_test(ctrl.frame.search_bar, 20, 12);
            let miss_ft = !chrome.widgets.at(1).*.hit_test(ctrl.frame.footer_bar, 20, 12);
            let hit_ft = chrome.widgets.at(1).*.hit_test(ctrl.frame.footer_bar, 20, ctrl.frame.footer_bar.y + 8);
            report.initial_matches = ctrl.match_count();
            report.initial_live_rows = ctrl.live_rows();
            report.initial_thumb_y = ctrl.frame.scrollbar_thumb.y;
            report.chrome_render_nonzero = init_checksum != 0;
            report.chrome_hit_test_ok = hit_sb && miss_ft && hit_ft;

            // All UI dispatch and chunked async search tasks run cooperatively under
            // `serial @w {}` — zero channels, zero atomics, zero Mutex.
            serial @w {
                search_loop: {
                    var active_search: Option<Task<@search_loop, bool>> = Option.None();

                    // Step 2a: Scroll down 5,000 pixels.
                    let _ = ctrl.dispatch(UiEvent.ScrollBy(5000), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    report.after_scroll_first_visible = ctrl.frame.first_visible;
                    report.after_scroll_live_rows = ctrl.live_rows();
                    report.after_scroll_destroyed = counters.destroyed_count();
                    report.after_scroll_thumb_y = ctrl.frame.scrollbar_thumb.y;

                    // Step 2b: Incremental scroll down 150px (5 rows) to verify partial recycling.
                    let small = ctrl.dispatch(UiEvent.ScrollBy(150), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    report.after_small_scroll_reused = small.sync_stats.reused;
                    report.after_small_scroll_created = small.sync_stats.created;
                    report.after_small_scroll_removed = small.sync_stats.removed;

                    // Step 3: Resize window to 960x620.
                    let _ = ctrl.dispatch(UiEvent.Resize(960, 620), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    report.after_resize_live_rows = ctrl.live_rows();

                    // Step 4a: Type `'4'` (gen=1, 2ms chunk delay so it stays mid-flight).
                    let o4a = ctrl.dispatch(UiEvent.CharInput(52u8), counters, 2u64);
                    let _ = refresh_view(ctrl, chrome);
                    cancel_active_search(active_search~);
                    let req4a = search.SearchRequest {
                        gen: o4a.search_gen,
                        query: ctrl.clone_query(),
                        delay_ms: o4a.search_delay_ms,
                    };
                    active_search = Option.Some(go@search_loop {
                        return search.run_chunked_search(req4a, catalog, is_gen_active, on_chunk, metrics, 500);
                    });
                    while chunks.gen1 == 0 {
                        yield_now();
                    }

                    // Step 4b: While `"4"` is mid-flight, type `'2'` (gen=2 -> `"42"`, superseding gen=1)
                    // and explicitly inject a stale gen=1 batch to verify strict generation filtering.
                    let o4b = ctrl.dispatch(UiEvent.CharInput(50u8), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    cancel_active_search(active_search~);
                    let req4b = search.SearchRequest {
                        gen: o4b.search_gen,
                        query: ctrl.clone_query(),
                        delay_ms: o4b.search_delay_ms,
                    };
                    active_search = Option.Some(go@search_loop {
                        return search.run_chunked_search(req4b, catalog, is_gen_active, on_chunk, metrics, 500);
                    });
                    var stale_vec: Vec<i64> = Vec.new();
                    stale_vec.push(9999);
                    let _ = ctrl.apply_search_update(1u64, stale_vec, false, counters);
                    while ctrl.searching {
                        yield_now();
                    }
                    report.superseded_search_matches = ctrl.match_count();

                    // Step 4c: Backspace -> restores `"4"` (gen=3 -> exact 1,111 matches).
                    let o4c = ctrl.dispatch(UiEvent.Backspace(), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    cancel_active_search(active_search~);
                    let req4c = search.SearchRequest {
                        gen: o4c.search_gen,
                        query: ctrl.clone_query(),
                        delay_ms: o4c.search_delay_ms,
                    };
                    active_search = Option.Some(go@search_loop {
                        return search.run_chunked_search(req4c, catalog, is_gen_active, on_chunk, metrics, 500);
                    });
                    while ctrl.searching {
                        yield_now();
                    }
                    report.backspace_query_ok = model.string_eq_bytes(ctrl.query^, "4");
                    report.backspace_search_matches = ctrl.match_count();

                    // Step 4d: Type `'2'` again -> `"42"` (gen=4 -> exact 111 matches `[42, 420, ..., 4299]`).
                    let o4d = ctrl.dispatch(UiEvent.CharInput(50u8), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    cancel_active_search(active_search~);
                    let req4d = search.SearchRequest {
                        gen: o4d.search_gen,
                        query: ctrl.clone_query(),
                        delay_ms: o4d.search_delay_ms,
                    };
                    active_search = Option.Some(go@search_loop {
                        return search.run_chunked_search(req4d, catalog, is_gen_active, on_chunk, metrics, 500);
                    });
                    while ctrl.searching {
                        yield_now();
                    }
                    report.final_search_query_ok = model.string_eq_bytes(ctrl.query^, "42");
                    let final_count = ctrl.match_count();
                    report.final_search_matches = final_count;
                    if final_count >= 2 {
                        report.final_search_first_id = ctrl.matches.at(0).*;
                        report.final_search_second_id = ctrl.matches.at(1).*;
                        report.final_search_last_id = ctrl.matches.at(final_count - 1).*;
                    }
                    let final_live = ctrl.live_rows();
                    report.final_search_live_rows = final_live;
                    let snap = ctrl.render_snapshot(catalog.items^);
                    let snap_rows_ok = snap.visible_rows.len() == final_live &&
                        snap.visible_rows.len() >= 2 &&
                        model.string_eq_bytes(snap.visible_rows.at(0).label^, "item_42 [io]") &&
                        model.string_eq_bytes(snap.visible_rows.at(1).label^, "item_420 [ui]") &&
                        model.string_eq_bytes(snap.status_text^, "111 matches") &&
                        model.string_eq_bytes(snap.query^, "42");
                    report.snapshot_ok = snap_rows_ok;

                    // Step 5: Click visible row 1 (`item_420`) at (120, 93).
                    let o5 = ctrl.dispatch(UiEvent.ClickAt(120, 93), counters, 0u64);
                    notify_selection_if_hit(o5, on_row_select);
                    let _ = refresh_view(ctrl, chrome);

                    // Step 6: Start slow `"9"` search (gen=5), wait until chunk 1 proves it is
                    // actively mid-flight, then immediately fire `CloseWindow` and cancel!
                    let o6 = ctrl.dispatch(UiEvent.QuerySet(model.make_string("9"), 10u64), counters, 0u64);
                    let _ = refresh_view(ctrl, chrome);
                    cancel_active_search(active_search~);
                    let req6 = search.SearchRequest {
                        gen: o6.search_gen,
                        query: ctrl.clone_query(),
                        delay_ms: o6.search_delay_ms,
                    };
                    active_search = Option.Some(go@search_loop {
                        return search.run_chunked_search(req6, catalog, is_gen_active, on_chunk, metrics, 500);
                    });
                    while chunks.gen5 == 0 {
                        yield_now();
                    }
                    let _ = ctrl.dispatch(UiEvent.CloseWindow(), counters, 0u64);
                    cancel_active_search(active_search~)
                }
            }

            // All `serial @w` tasks have drained deterministically before reaching here.
            report.stale_batches_discarded = ctrl.stale_discarded;
            report.clicked_match_pos = sel_log.last_match_pos;
            report.clicked_item_id = sel_log.last_item_id;
            report.click_callback_count = sel_log.clicks;
            report.stale_key_checks_ok = ctrl.stale_ok;
            report.tasks_started = metrics.started();
            report.tasks_finished = metrics.finished();
            report.tasks_cancelled = metrics.cancelled();
            // Exiting `w:` drops `ctrl` (`viewport` + `Pool<RowWidget<@app>>`),
            // chrome `Widget@w` objects, and `(dyn Fn^)@w` closures.
        }

        // Outside window scope `w:`: every single RowWidget MUST be destroyed!
        report.rows_created = counters.created_count();
        report.rows_destroyed = counters.destroyed_count();
    }

    return report;
}
