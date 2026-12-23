// Unified ZUI Virtual List AppController & typed UI event loop shared by BOTH
// the headless CI driver (`main.zil`) and the Win32 GDI host (`win32_host.zil`).
//
// Owns:
// - Multi-character query buffer (`CharInput(u8)`, `Backspace`, `QuerySet`)
// - Real `Viewport<@c>` backed by `Pool<RowWidget<@c>>` + `Vec<VisibleSlot<@self.pool>>`
// - Real chunked async search coordination (`query_gen` superseding & stale-batch rejection)
// - Shared `UiEvent` dispatch (`ClickAt` -> `layout.hit_test_row` + `Viewport.hit_test_visible_rows`
//   + `(dyn Fn^)@w` row selection callback, `ScrollBy`, `Resize`, `SearchBatch`, `CloseWindow`)
// - Real `render_snapshot` directly materializing visible rows from `Viewport<@c>`

import std.int
import std.string
import std.task
import layout
import model
import search

pub enum UiEvent {
    CharInput(u8);
    Backspace;
    QuerySet(string.String, u64);
    ScrollBy(i64);
    ClickAt(i64, i64);
    Resize(i64, i64);
    SearchBatch(search.SearchUpdate);
    CloseWindow;
}

pub struct SelectionLog {
    pub clicks: Cell<i64>;
    pub last_match_pos: Cell<i64>;
    pub last_item_id: Cell<i64>;
    pub last_checksum: Cell<i64>;
}

impl SelectionLog {
    pub fn new() -> SelectionLog {
        return SelectionLog {
            clicks: Cell.new(0i64),
            last_match_pos: Cell.new(-1i64),
            last_item_id: Cell.new(-1i64),
            last_checksum: Cell.new(0i64),
        }
    }
}

pub struct DispatchOutcome {
    pub event_kind: i32;
    pub needs_repaint: bool;
    pub start_search: bool;
    pub search_gen: u64;
    pub search_delay_ms: u64;
    pub should_close: bool;
    pub sync_stats: model.SyncStats;
    pub hit_match_pos: i64;
    pub hit_item_id: i64;
}

pub struct RenderSnapshot {
    pub query: string.String;
    pub status_text: string.String;
    pub footer_text: string.String;
    pub title_text: string.String;
    pub frame: layout.FrameLayout;
    pub searching: bool;
    pub match_count: i64;
    pub rows_alive: i64;
    pub selected_match_pos: i64;
    pub selected_item_id: i64;
    pub query_gen: u64;
    pub visible_rows: Vec<model.VisibleRowDisplay>;
}

fn empty_sync_stats() -> model.SyncStats {
    return model.SyncStats {
        removed: 0,
        created: 0,
        reused: 0,
        stale_check_passed: true,
    }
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
    }
}

fn z_fallback() -> layout.FrameLayout {
    layout.compute(800, 560, 0, 0) match {
        .ok(f) => { return f }
        .err(_) => {
            // 800x560 is always valid.
            loop {}
        }
    }
}

fn compute_or_fallback(width: i64, height: i64, scroll_y: i64, total: i64) -> layout.FrameLayout {
    let safe_w = if width >= 280 { width } else { 280 }
    let safe_h = if height >= 160 { height } else { 160 }
    layout.compute(safe_w, safe_h, scroll_y, total) match {
        .ok(f) => { return f }
        .err(_) => { return z_fallback() }
    }
}

fn append_i64(dst: string.String~, value: i64) {
    let dec = int.format_i64(value)
    let _ = string.append(dst, dec.bytes[0..dec.len]^, model.string_byte_limit())
}

fn format_status_text(searching: bool, match_count: i64) -> string.String {
    if searching {
        return model.make_string("Searching...")
    }
    var s = string.empty()
    append_i64(s~, match_count)
    let _ = string.append(s~, " matches", model.string_byte_limit())
    return s
}

fn format_footer_text(rows_alive: i64, selected_item_id: i64, query_gen: u64) -> string.String {
    var s = model.make_string("rows=")
    append_i64(s~, rows_alive)
    if selected_item_id >= 0 {
        let _ = string.append(s~, " | selected=item_", model.string_byte_limit())
        append_i64(s~, selected_item_id)
    } else {
        let _ = string.append(s~, " | selected=none", model.string_byte_limit())
    }
    let _ = string.append(s~, " | gen=", model.string_byte_limit())
    append_i64(s~, i64(query_gen))
    return s
}

fn format_title_text(query: string.String^, searching: bool, match_count: i64) -> string.String {
    var s = model.make_string("ZIL 0.10 Virtual List - ")
    if string.is_empty(query) {
        let _ = string.append(s~, "All ", model.string_byte_limit())
        append_i64(s~, match_count)
        let _ = string.append(s~, " Items", model.string_byte_limit())
        return s
    }
    let _ = string.append(s~, "\"", model.string_byte_limit())
    let _ = string.append(s~, string.as_bytes(query), model.string_byte_limit())
    let _ = string.append(s~, "\" (", model.string_byte_limit())
    if searching {
        let _ = string.append(s~, "Searching...", model.string_byte_limit())
    } else {
        append_i64(s~, match_count)
        let _ = string.append(s~, " matches", model.string_byte_limit())
    }
    let _ = string.append(s~, ")", model.string_byte_limit())
    return s
}

pub fn cancel_active_search<@s>(active: Option<Task<@s, bool>>~) {
    let prev = replace(active.*, Option.None())
    prev match {
        Option.Some(t) => {
            let _ = t.cancel()
        }
        Option.None() => {}
    }
}

// Single authoritative application controller shared by headless `main.zil` and
// interactive `win32_host.zil`.
pub struct AppController<@c> {
    pub width: i64;
    pub height: i64;
    pub scroll_y: i64;
    pub query: string.String;
    pub query_gen: u64;
    pub searching: bool;
    pub closing: bool;
    pub selected_match_pos: i64;
    pub selected_item_id: i64;
    pub stale_discarded: i64;
    pub stale_ok: bool;
    pub matches: Vec<i64>;
    pub frame: layout.FrameLayout;
    pub viewport: model.Viewport<@c>;
}

impl<@c> AppController<@c> {
    pub fn new(
        items: Vec<model.CatalogItem>^,
        width: i64,
        height: i64,
    ) -> AppController<@c> {
        let query = model.make_string("")
        let matches = search.filter_all_sync(items, query^)
        let frame = compute_or_fallback(width, height, 0, matches.len())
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
        }
    }

    // Populates initial visible viewport rows in-place after AppController is anchored.
    pub fn init_viewport(self~, counters: model.RowCounters@c) {
        let _ = self.sync_viewport(counters)
    }

    pub fn live_rows(self^) -> i64 {
        return self.viewport.live_rows()
    }

    pub fn match_count(self^) -> i64 {
        return self.matches.len()
    }

    pub fn clone_query(self^) -> string.String {
        return model.clone_string(self.query^)
    }

    fn sync_viewport(self~, counters: model.RowCounters@c) -> model.SyncStats {
        let first = self.frame.first_visible
        let last = self.frame.last_visible
        let sel = self.selected_match_pos
        let window = model.slice_window(self.matches^, first, last)
        let stats = self.viewport.sync(window, first, sel, counters)
        if !stats.stale_check_passed {
            self.stale_ok = false
        }
        return stats
    }

    fn begin_new_search(self~, counters: model.RowCounters@c, delay_ms: u64) -> DispatchOutcome {
        self.query_gen += 1u64
        self.matches = Vec.new()
        self.scroll_y = 0
        self.selected_match_pos = -1
        self.selected_item_id = -1
        self.searching = true
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, 0)
        let stats = self.sync_viewport(counters)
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
        }
    }

    pub fn apply_search_update(
        self~,
        upd: search.SearchUpdate,
        counters: model.RowCounters@c,
    ) -> model.SyncStats {
        if upd.gen != self.query_gen {
            self.stale_discarded += 1
        } else {
            var i: i64 = 0
            while i < upd.matches.len() {
                let id: i64 = upd.matches.at(i).*
                self.matches.push(id)
                i += 1
            }
            if upd.done {
                self.searching = false
            }
        }
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, self.matches.len())
        self.scroll_y = self.frame.clamped_scroll_y
        return self.sync_viewport(counters)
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
                    return empty_outcome(self.query_gen)
                }
                return self.begin_new_search(counters, default_delay_ms)
            }
            UiEvent.Backspace() => {
                if !model.pop_query_char(self.query~) {
                    return empty_outcome(self.query_gen)
                }
                return self.begin_new_search(counters, default_delay_ms)
            }
            UiEvent.QuerySet(next_q, delay_ms) => {
                self.query = next_q
                return self.begin_new_search(counters, delay_ms)
            }
            UiEvent.ScrollBy(delta) => {
                self.scroll_y += delta
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len(),
                )
                self.scroll_y = self.frame.clamped_scroll_y
                let stats = self.sync_viewport(counters)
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
                }
            }
            UiEvent.Resize(new_w, new_h) => {
                self.width = new_w
                self.height = new_h
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len(),
                )
                self.scroll_y = self.frame.clamped_scroll_y
                let stats = self.sync_viewport(counters)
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
                }
            }
            UiEvent.ClickAt(cx, cy) => {
                let layout_pos = layout.hit_test_row(self.frame^, cx, cy)
                let (hit_pos, hit_item) = self.viewport.hit_test_visible_rows(self.frame, cx, cy)
                if layout_pos >= 0 && hit_pos == layout_pos {
                    self.selected_match_pos = hit_pos
                    self.selected_item_id = hit_item
                    let stats = self.sync_viewport(counters)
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
                    }
                }
                var miss = empty_outcome(self.query_gen)
                miss.event_kind = 3
                return miss
            }
            UiEvent.SearchBatch(upd) => {
                let stats = self.apply_search_update(upd, counters)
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
                }
            }
            UiEvent.CloseWindow() => {
                self.closing = true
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
                }
            }
        }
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
        }
    }

    pub fn render_rows_pass(self^) -> i64 with sync {
        return self.viewport.render_rows(self.frame)
    }

    // Builds an immutable display snapshot directly from the live `Viewport<@c>` pool.
    pub fn render_snapshot(self^, items: Vec<model.CatalogItem>^) -> RenderSnapshot {
        let rows = self.viewport.snapshot_visible_rows(items, self.frame)
        let alive = self.viewport.live_rows()
        let count = self.matches.len()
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
        }
    }

    // Returns the client-area center `(x, y)` of the `visible_offset`-th currently visible row.
    pub fn row_click_center(self^, visible_offset: i64) -> (i64, i64) {
        let pos = self.frame.first_visible + visible_offset
        let rr = layout.row_rect(self.frame^, pos)
        return (rr.x + 24, rr.y + rr.height / 2)
    }
}

pub struct ChromeSummary {
    pub query_len: i64;
    pub match_count: i64;
    pub searching: bool;
    pub query_gen: u64;
    pub rows_alive: i64;
    pub selected_item_id: i64;
    pub frame: layout.FrameLayout;
}

// Updates scope-allocated chrome widgets from a Copy summary and renders them.
pub fn sync_chrome<@w>(
    summary: ChromeSummary,
    search_bar: model.SearchBarWidget@w,
    status_bar: model.StatusBarWidget@w,
    chrome: Vec<dyn model.Widget@w>^,
) -> i64 {
    search_bar.query_len = summary.query_len
    search_bar.match_count = summary.match_count
    search_bar.searching = summary.searching
    search_bar.query_gen = summary.query_gen
    status_bar.rows_alive = summary.rows_alive
    status_bar.total_matches = summary.match_count
    status_bar.selected_item = summary.selected_item_id
    status_bar.query_gen = summary.query_gen
    return model.render_chrome(chrome, summary.frame)
}

// Fires the scope-allocated `(dyn Fn^)@w` row-selection callback when a ClickAt hit a visible row.
pub fn notify_selection_if_hit<@w>(
    outcome: DispatchOutcome,
    on_row_select: (dyn Fn^(i64, i64) -> i64)@w,
) {
    if outcome.hit_match_pos >= 0 {
        let _ = on_row_select(outcome.hit_match_pos, outcome.hit_item_id)
    }
}

pub struct ScenarioReport {
    pub initial_matches: i64;
    pub initial_live_rows: i64;
    pub initial_thumb_y: i64;
    pub after_scroll_first_visible: i64;
    pub after_scroll_live_rows: i64;
    pub after_scroll_destroyed: i64;
    pub after_scroll_thumb_y: i64;
    pub after_small_scroll_reused: i64;
    pub after_small_scroll_created: i64;
    pub after_small_scroll_removed: i64;
    pub after_resize_live_rows: i64;
    pub superseded_search_matches: i64;
    pub backspace_query_ok: bool;
    pub backspace_search_matches: i64;
    pub final_search_query_ok: bool;
    pub final_search_matches: i64;
    pub final_search_first_id: i64;
    pub final_search_second_id: i64;
    pub final_search_last_id: i64;
    pub final_search_live_rows: i64;
    pub snapshot_ok: bool;
    pub stale_batches_discarded: i64;
    pub clicked_match_pos: i64;
    pub clicked_item_id: i64;
    pub click_callback_count: i64;
    pub rows_created: i64;
    pub rows_destroyed: i64;
    pub tasks_started: i64;
    pub tasks_finished: i64;
    pub tasks_cancelled: i64;
    pub stale_key_checks_ok: bool;
    pub chrome_render_nonzero: bool;
    pub chrome_hit_test_ok: bool;
}

enum PollResult {
    FromUi(UiEvent);
    FromSearch(search.SearchUpdate);
    Closed;
}

fn poll_next_event(
    ui_chan: task.Chan<UiEvent>^,
    search_chan: task.Chan<search.SearchUpdate>^,
) -> PollResult {
    return select {
        ev = ui_chan.recv() => {
            ev match {
                Option.Some(e) => PollResult.FromUi(e),
                Option.None() => PollResult.Closed(),
            }
        },
        upd = search_chan.recv() => {
            upd match {
                Option.Some(u) => PollResult.FromSearch(u),
                Option.None() => PollResult.Closed(),
            }
        },
    }
}

// Runs the full scripted end-to-end headless scenario driving `AppController`:
//   1. Initial 10,000-item render (only visible viewport rows materialized)
//   2. Scroll down 5,000px + small 150px incremental scroll (recycling & stale keys)
//   3. Window resize (960x620)
//   4. Multi-char typing:
//        a. `CharInput('4')` (slow chunk delay -> mid-flight)
//        b. mid-flight `CharInput('2')` -> `"42"` supersedes `"4"` -> exact 111 matches
//           + stale gen=1 batch rejection
//        c. `Backspace` -> restores `"4"` -> exact 1,111 matches
//        d. `CharInput('2')` -> `"42"` -> exact 111 matches `[42, 420, ..., 4299]`
//           + `render_snapshot` verification (`"item_42 [io]"`, `"item_420 [ui]"`, `"111 matches"`)
//   5. `ClickAt` row 1 (`item_420`) through `layout.hit_test_row` + `RowWidget.hit_test` + `(dyn Fn^)@w`
//   6. Start slow `"9"` search (`QuerySet("9", 10ms)`) and fire `CloseWindow` mid-flight,
//      then assert exact `rows_created == rows_destroyed` and `tasks_started == tasks_finished`.
pub fn run_scripted_scenario() -> ScenarioReport {
    let items = model.build_catalog(model.dataset_size())
    let metrics = search.SearchMetrics.new()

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
    }

    app: {
        // Outer `app` scope holds `RowCounters` so it outlives window scope `w`
        // and observes every RowWidget Drop during teardown.
        let counters = model.RowCounters.new()@app

        w: {
            var ctrl = AppController::<@app>.new(items^, 800, 560)
            ctrl.init_viewport(counters)

            // Scope-allocated chrome widgets (`dyn Widget@w`, zero heap per widget).
            let search_bar_w = model.SearchBarWidget {
                query_len: 0,
                match_count: ctrl.match_count(),
                searching: false,
                query_gen: 0u64,
            }@w
            let status_bar_w = model.StatusBarWidget {
                rows_alive: ctrl.live_rows(),
                total_matches: ctrl.match_count(),
                selected_item: -1,
                query_gen: 0u64,
            }@w
            var chrome = Vec::<dyn model.Widget@w>.new()
            chrome.push(search_bar_w)
            chrome.push(status_bar_w)

            // Scope-allocated selection log and `(dyn Fn^)@w` callbacks (zero heap).
            let sel_log = SelectionLog.new()@w
            let row_score_fn: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                return pos * 1000 + item_id
            })@w
            let on_row_select: (dyn Fn^(i64, i64) -> i64)@w = (move (pos: i64, item_id: i64) -> i64 => {
                let score = row_score_fn(pos, item_id)
                sel_log.clicks.set(sel_log.clicks.get() + 1)
                sel_log.last_match_pos.set(pos)
                sel_log.last_item_id.set(item_id)
                sel_log.last_checksum.set(score)
                return score
            })@w

            let init_checksum = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass()
            let hit_sb = chrome.at(0).*.hit_test(ctrl.frame.search_bar, 20, 12)
            let miss_ft = !chrome.at(1).*.hit_test(ctrl.frame.footer_bar, 20, 12)
            let hit_ft = chrome.at(1).*.hit_test(ctrl.frame.footer_bar, 20, ctrl.frame.footer_bar.y + 8)
            report.initial_matches = ctrl.match_count()
            report.initial_live_rows = ctrl.live_rows()
            report.initial_thumb_y = ctrl.frame.scrollbar_thumb.y
            report.chrome_render_nonzero = init_checksum != 0
            report.chrome_hit_test_ok = hit_sb && miss_ft && hit_ft

            // Channels & concurrency primitives for the event loop.
            let ui_chan = task.Chan::<UiEvent>.new(32i64)
            let search_chan = task.Chan::<search.SearchUpdate>.new(64i64)
            let active_gen = AtomicI64.new(0i64)
            let shutdown_flag = AtomicI32.new(0)
            let stage_ready = AtomicI32.new(0)

            // Scripted event driver running concurrently as a child task in `w`.
            let driver_task = go@w {
                // Step 2a: Scroll down 5,000 pixels.
                let _ = ui_chan.send(UiEvent.ScrollBy(5000))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 1 {
                    yield_now()
                }

                // Step 2b: Incremental scroll down 150px (5 rows) to verify partial recycling.
                let _ = ui_chan.send(UiEvent.ScrollBy(150))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 2 {
                    yield_now()
                }

                // Step 3: Resize window to 960x620.
                let _ = ui_chan.send(UiEvent.Resize(960, 620))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 3 {
                    yield_now()
                }

                // Step 4a: Type `'4'` (gen=1, starts mid-flight search for `"4"`).
                let _ = ui_chan.send(UiEvent.CharInput(52u8))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 4 {
                    yield_now()
                }

                // Step 4b: While `"4"` is mid-flight, type `'2'` (gen=2 -> `"42"`, superseding gen=1)
                // and inject an explicit stale gen=1 SearchBatch to verify strict gen filtering.
                let _ = ui_chan.send(UiEvent.CharInput(50u8))
                var stale_vec: Vec<i64> = Vec.new()
                stale_vec.push(9999)
                let _ = ui_chan.send(UiEvent.SearchBatch(search.SearchUpdate {
                    gen: 1u64,
                    scanned: 500,
                    total: 10000,
                    done: false,
                    matches: stale_vec,
                }))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 5 {
                    yield_now()
                }

                // Step 4c: Backspace -> restores `"4"` (gen=3 -> exact 1,111 matches).
                let _ = ui_chan.send(UiEvent.Backspace())
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 6 {
                    yield_now()
                }

                // Step 4d: Type `'2'` again -> `"42"` (gen=4 -> exact 111 matches `[42, 420, ..., 4299]`).
                let _ = ui_chan.send(UiEvent.CharInput(50u8))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 7 {
                    yield_now()
                }

                // Step 5: Click visible row 1 (`item_420`) at (120, 93).
                let _ = ui_chan.send(UiEvent.ClickAt(120, 93))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 8 {
                    yield_now()
                }

                // Step 6: Start slow `"9"` search (gen=5), wait until chunk 1 proves it is
                // actively mid-flight, then immediately fire `CloseWindow`!
                let _ = ui_chan.send(UiEvent.QuerySet(model.make_string("9"), 10u64))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 9 {
                    yield_now()
                }
                let _ = ui_chan.send(UiEvent.CloseWindow())
            }

            // Main event loop with structured search task scope `search_loop`.
            search_loop: {
                var active_search: Option<Task<@search_loop, bool>> = Option.None()
                var scroll_step: i32 = 0
                var seen_gen1_chunk: bool = false
                var seen_gen5_chunk: bool = false

                loop {
                    let polled = poll_next_event(ui_chan^, search_chan^)
                    var should_close = false

                    polled match {
                        PollResult.Closed() => {
                            should_close = true
                        }
                        PollResult.FromSearch(upd) => {
                            if upd.gen == 1u64 && !seen_gen1_chunk {
                                seen_gen1_chunk = true
                                atomic_store_ordered(stage_ready^, 4, MemoryOrder.Release)
                            }
                            if upd.gen == 5u64 && !seen_gen5_chunk {
                                seen_gen5_chunk = true
                                atomic_store_ordered(stage_ready^, 9, MemoryOrder.Release)
                            }
                            let _ = ctrl.apply_search_update(upd, counters)
                            let _ = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass()

                            if ctrl.query_gen == 2u64 && !ctrl.searching {
                                report.superseded_search_matches = ctrl.match_count()
                                atomic_store_ordered(stage_ready^, 5, MemoryOrder.Release)
                            } else if ctrl.query_gen == 3u64 && !ctrl.searching {
                                report.backspace_query_ok = model.string_eq_bytes(ctrl.query^, "4")
                                report.backspace_search_matches = ctrl.match_count()
                                atomic_store_ordered(stage_ready^, 6, MemoryOrder.Release)
                            } else if ctrl.query_gen == 4u64 && !ctrl.searching {
                                report.final_search_query_ok = model.string_eq_bytes(ctrl.query^, "42")
                                report.final_search_matches = ctrl.match_count()
                                if ctrl.matches.len() >= 2 {
                                    report.final_search_first_id = ctrl.matches.at(0).*
                                    report.final_search_second_id = ctrl.matches.at(1).*
                                    report.final_search_last_id = ctrl.matches.at(ctrl.matches.len() - 1).*
                                }
                                report.final_search_live_rows = ctrl.live_rows()
                                let snap = ctrl.render_snapshot(items^)
                                let snap_rows_ok = snap.visible_rows.len() == ctrl.live_rows() &&
                                    snap.visible_rows.len() >= 2 &&
                                    model.string_eq_bytes(snap.visible_rows.at(0).label^, "item_42 [io]") &&
                                    model.string_eq_bytes(snap.visible_rows.at(1).label^, "item_420 [ui]") &&
                                    model.string_eq_bytes(snap.status_text^, "111 matches") &&
                                    model.string_eq_bytes(snap.query^, "42")
                                report.snapshot_ok = snap_rows_ok
                                atomic_store_ordered(stage_ready^, 7, MemoryOrder.Release)
                            }
                        }
                        PollResult.FromUi(ev) => {
                            // Give gen=1 (initial `'4'`) a 2ms chunk delay so it stays mid-flight
                            // until `'2'` supersedes it; subsequent typing runs at full speed.
                            let char_delay: u64 = if ctrl.query_gen == 0u64 { 2u64 } else { 0u64 }

                            let outcome = ctrl.dispatch(ev, counters, char_delay)
                            notify_selection_if_hit(outcome, on_row_select)
                            let _ = sync_chrome(ctrl.chrome_summary(), search_bar_w, status_bar_w, chrome^) + ctrl.render_rows_pass()

                            if outcome.start_search {
                                atomic_store_ordered(
                                    active_gen^,
                                    i64(outcome.search_gen),
                                    MemoryOrder.Release,
                                )
                                cancel_active_search(active_search~)
                                let spawn_gen = outcome.search_gen
                                let spawn_q = ctrl.clone_query()
                                let spawn_delay = outcome.search_delay_ms
                                let t = go@search_loop search.run_chunked_search(
                                    spawn_gen,
                                    spawn_q,
                                    items^,
                                    active_gen^,
                                    shutdown_flag^,
                                    search_chan^,
                                    metrics^,
                                    500,
                                    spawn_delay,
                                )
                                active_search = Option.Some(t)
                            }

                            if outcome.event_kind == 1 {
                                scroll_step += 1
                                if scroll_step == 1 {
                                    report.after_scroll_first_visible = ctrl.frame.first_visible
                                    report.after_scroll_live_rows = ctrl.live_rows()
                                    report.after_scroll_destroyed = counters.destroyed_count()
                                    report.after_scroll_thumb_y = ctrl.frame.scrollbar_thumb.y
                                    atomic_store_ordered(stage_ready^, 1, MemoryOrder.Release)
                                } else if scroll_step == 2 {
                                    report.after_small_scroll_reused = outcome.sync_stats.reused
                                    report.after_small_scroll_created = outcome.sync_stats.created
                                    report.after_small_scroll_removed = outcome.sync_stats.removed
                                    atomic_store_ordered(stage_ready^, 2, MemoryOrder.Release)
                                }
                            } else if outcome.event_kind == 2 {
                                report.after_resize_live_rows = ctrl.live_rows()
                                atomic_store_ordered(stage_ready^, 3, MemoryOrder.Release)
                            } else if outcome.event_kind == 3 {
                                atomic_store_ordered(stage_ready^, 8, MemoryOrder.Release)
                            }

                            if outcome.should_close {
                                should_close = true
                            }
                        }
                    }

                    if should_close {
                        atomic_store_ordered(shutdown_flag^, 1, MemoryOrder.Release)
                        search_chan.close()
                        ui_chan.close()
                        cancel_active_search(active_search~)
                        break
                    }
                }
            }

            driver_task.wait()

            report.stale_batches_discarded = ctrl.stale_discarded
            report.clicked_match_pos = sel_log.last_match_pos.get()
            report.clicked_item_id = sel_log.last_item_id.get()
            report.click_callback_count = sel_log.clicks.get()
            report.stale_key_checks_ok = ctrl.stale_ok
            // Exiting `w:` drops `ctrl` (`viewport` + `Pool<RowWidget<@app>>`),
            // chrome `Widget@w` objects, and `(dyn Fn^)@w` closures.
        }

        // Outside window scope `w:`: every single RowWidget MUST be destroyed!
        report.rows_created = counters.created_count()
        report.rows_destroyed = counters.destroyed_count()
    }

    report.tasks_started = metrics.started()
    report.tasks_finished = metrics.finished()
    report.tasks_cancelled = metrics.cancelled()
    return report
}
