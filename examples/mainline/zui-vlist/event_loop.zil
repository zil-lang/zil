// Typed UI event loop combining `UiEvent`, `std.task.Chan`, `select`,
// scope-placed `dyn Widget@w` chrome + `(dyn Fn~)@w` callbacks, `Pool<RowWidget<@c>>`
// virtualization, and deterministic mid-search close & leak verification.

import std.string
import std.task
import layout
import model
import search

pub enum UiEvent {
    QueryChanged(string.String, u64);
    ScrollBy(i64);
    ClickRow(i64, i64);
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
    pub final_search_matches: i64;
    pub final_search_first_id: i64;
    pub final_search_second_id: i64;
    pub final_search_last_id: i64;
    pub final_search_live_rows: i64;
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

fn cancel_active_search<@s>(active: Option<Task<@s, bool>>~) {
    let prev = replace(active.*, Option.None())
    prev match {
        Option.Some(t) => {
            let _ = t.cancel()
        }
        Option.None() => {}
    }
}

fn apply_search_update(
    upd: search.SearchUpdate,
    query_gen: u64,
    stale_discarded: i64~,
    matches: Vec<i64>~,
    searching: bool~,
    width: i64,
    height: i64,
    scroll_y: i64~,
) -> layout.FrameLayout {
    if upd.gen != query_gen {
        stale_discarded.* += 1
    } else {
        var i: i64 = 0
        while i < upd.matches.len() {
            let id: i64 = upd.matches.at(i).*
            matches.push(id)
            i += 1
        }
        if upd.done {
            searching.* = false
        }
    }
    let frame = compute_or_fallback(width, height, scroll_y.*, matches.len())
    scroll_y.* = frame.clamped_scroll_y
    return frame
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
    layout.compute(width, height, scroll_y, total) match {
        .ok(f) => { return f }
        .err(_) => { return z_fallback() }
    }
}

// Runs the full scripted end-to-end headless scenario:
//   1. Initial 10,000-item render (only visible viewport rows materialized)
//   2. Scroll down 5,000px + small 150px incremental scroll (verifying recycling & stale keys)
//   3. Window resize (960x620)
//   4. Rapid typing: `"item_4"` superseded mid-flight by `"item_42"` + stale batch rejection
//   5. Click visible row 1 (`item_420`) invoking `(dyn Fn^)@w` callback
//   6. Start slow `"item_9"` search and fire `CloseWindow` mid-flight, then assert
//      exact `rows_created == rows_destroyed` and `tasks_started == tasks_finished`!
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
        final_search_matches: 0,
        final_search_first_id: -1,
        final_search_second_id: -1,
        final_search_last_id: -1,
        final_search_live_rows: 0,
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
        // Place RowCounters in outer `app` scope so it outlives the window scope `w`
        // and observes every single RowWidget Drop when `w` tears down.
        let counters = model.RowCounters.new()@app

        w: {
            var width: i64 = 800
            var height: i64 = 560
            var scroll_y: i64 = 0
            var query = model.make_string("")
            var query_gen: u64 = 0u64
            var searching: bool = false
            var selected_match_pos: i64 = -1
            var selected_item_id: i64 = -1
            var stale_discarded: i64 = 0
            var stale_ok: bool = true

            var matches = search.filter_all_sync(items^, query^)
            var viewport = model.Viewport::<@app>.new()

            // Scope-allocated chrome widgets (`dyn Widget@w`, zero heap per widget).
            let search_bar_w = model.SearchBarWidget {
                query_len: 0,
                match_count: matches.len(),
                searching: false,
                query_gen: 0u64,
            }@w
            let status_bar_w = model.StatusBarWidget {
                rows_alive: 0,
                total_matches: matches.len(),
                selected_item: -1,
                query_gen: 0u64,
            }@w
            var chrome = Vec::<dyn model.Widget@w>.new()
            chrome.push(search_bar_w)
            chrome.push(status_bar_w)

            // Scope-allocated selection log and `(dyn Fn^)@w` callbacks (zero heap).
            let sel_log = SelectionLog {
                clicks: Cell.new(0i64),
                last_match_pos: Cell.new(-1i64),
                last_item_id: Cell.new(-1i64),
                last_checksum: Cell.new(0i64),
            }@w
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

            // Initial layout & viewport sync for 10,000 items.
            var frame = compute_or_fallback(width, height, scroll_y, matches.len())
            let init_stats = viewport.sync(
                model.slice_window(matches^, frame.first_visible, frame.last_visible),
                frame.first_visible,
                selected_match_pos,
                counters,
            )
            if !init_stats.stale_check_passed {
                stale_ok = false
            }
            status_bar_w.rows_alive = viewport.live_rows()
            let init_checksum = model.render_chrome(chrome^, frame) + viewport.render_rows(frame)
            let hit_sb = chrome.at(0).*.hit_test(frame.search_bar, 20, 12)
            let miss_ft = !chrome.at(1).*.hit_test(frame.footer_bar, 20, 12)
            let hit_ft = chrome.at(1).*.hit_test(frame.footer_bar, 20, frame.footer_bar.y + 8)
            report.initial_matches = matches.len()
            report.initial_live_rows = viewport.live_rows()
            report.initial_thumb_y = frame.scrollbar_thumb.y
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

                // Step 4a: Start `"item_4"` search with chunk delay so it is mid-flight.
                let _ = ui_chan.send(UiEvent.QueryChanged(model.make_string("item_4"), 2u64))
                // Wait until at least one chunk of `"item_4"` has been observed by the UI loop.
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 4 {
                    yield_now()
                }

                // Step 4b: Rapidly supersede with `"item_42"` while `"item_4"` is still running,
                // and also inject an explicit stale SearchBatch for gen=1 to prove strict gen filtering.
                let _ = ui_chan.send(UiEvent.QueryChanged(model.make_string("item_42"), 0u64))
                var stale_vec: Vec<i64> = Vec.new()
                stale_vec.push(9999)
                let _ = ui_chan.send(UiEvent.SearchBatch(search.SearchUpdate {
                    gen: 1u64,
                    scanned: 500,
                    total: 10000,
                    done: false,
                    matches: stale_vec,
                }))

                // Wait until `"item_42"` search completes.
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 5 {
                    yield_now()
                }

                // Step 5: Click row 1 (which is `item_420` in `"item_42"` results).
                // In 960x620 layout: search_bar=44, gap=4 => viewport.y=48; row 1 center is y = 48 + 30 + 15 = 93.
                let _ = ui_chan.send(UiEvent.ClickRow(120, 93))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 6 {
                    yield_now()
                }

                // Step 6: Start a slow `"item_9"` search, wait deterministically until chunk 1
                // proves the search is actively mid-flight, then immediately fire `CloseWindow`!
                let _ = ui_chan.send(UiEvent.QueryChanged(model.make_string("item_9"), 10u64))
                while atomic_load_ordered(stage_ready^, MemoryOrder.Acquire) < 7 {
                    yield_now()
                }
                let _ = ui_chan.send(UiEvent.CloseWindow())
            }

            // Main event loop with structured search task scope `search_loop`.
            search_loop: {
                var active_search: Option<Task<@search_loop, bool>> = Option.None()
                var scroll_step: i32 = 0
                var seen_gen1_chunk: bool = false
                var seen_gen3_chunk: bool = false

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
                            if upd.gen == 3u64 && !seen_gen3_chunk {
                                seen_gen3_chunk = true
                                atomic_store_ordered(stage_ready^, 7, MemoryOrder.Release)
                            }
                            frame = apply_search_update(
                                upd,
                                query_gen,
                                stale_discarded~,
                                matches~,
                                searching~,
                                width,
                                height,
                                scroll_y~,
                            )
                            let sync_stats = viewport.sync(
                                model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                frame.first_visible,
                                selected_match_pos,
                                counters,
                            )
                            if !sync_stats.stale_check_passed {
                                stale_ok = false
                            }
                            search_bar_w.match_count = matches.len()
                            search_bar_w.searching = searching
                            status_bar_w.rows_alive = viewport.live_rows()
                            status_bar_w.total_matches = matches.len()
                            let _ = model.render_chrome(chrome^, frame) + viewport.render_rows(frame)

                            if query_gen == 2u64 && !searching {
                                report.final_search_matches = matches.len()
                                if matches.len() >= 2 {
                                    report.final_search_first_id = matches.at(0).*
                                    report.final_search_second_id = matches.at(1).*
                                    report.final_search_last_id = matches.at(matches.len() - 1).*
                                }
                                report.final_search_live_rows = viewport.live_rows()
                                atomic_store_ordered(stage_ready^, 5, MemoryOrder.Release)
                            }
                        }
                        PollResult.FromUi(ev) => {
                            ev match {
                                UiEvent.QueryChanged(next_q, delay_ms) => {
                                    query = next_q
                                    query_gen += 1u64
                                    atomic_store_ordered(active_gen^, i64(query_gen), MemoryOrder.Release)
                                    cancel_active_search(active_search~)

                                    matches = Vec.new()
                                    scroll_y = 0
                                    selected_match_pos = -1
                                    searching = true
                                    frame = compute_or_fallback(width, height, scroll_y, 0)
                                    let q_stats = viewport.sync(
                                        model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                        frame.first_visible,
                                        selected_match_pos,
                                        counters,
                                    )
                                    if !q_stats.stale_check_passed {
                                        stale_ok = false
                                    }

                                    search_bar_w.query_len = string.byte_len(query^)
                                    search_bar_w.match_count = 0
                                    search_bar_w.searching = true
                                    search_bar_w.query_gen = query_gen
                                    status_bar_w.rows_alive = viewport.live_rows()
                                    status_bar_w.total_matches = 0
                                    status_bar_w.query_gen = query_gen

                                    let spawn_gen = query_gen
                                    let spawn_q = model.clone_string(query^)
                                    let spawn_delay = delay_ms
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
                                UiEvent.ScrollBy(delta) => {
                                    scroll_y += delta
                                    frame = compute_or_fallback(width, height, scroll_y, matches.len())
                                    scroll_y = frame.clamped_scroll_y
                                    let s_stats = viewport.sync(
                                        model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                        frame.first_visible,
                                        selected_match_pos,
                                        counters,
                                    )
                                    if !s_stats.stale_check_passed {
                                        stale_ok = false
                                    }
                                    status_bar_w.rows_alive = viewport.live_rows()
                                    let _ = model.render_chrome(chrome^, frame) + viewport.render_rows(frame)
                                    scroll_step += 1
                                    if scroll_step == 1 {
                                        report.after_scroll_first_visible = frame.first_visible
                                        report.after_scroll_live_rows = viewport.live_rows()
                                        report.after_scroll_destroyed = counters.destroyed_count()
                                        report.after_scroll_thumb_y = frame.scrollbar_thumb.y
                                        atomic_store_ordered(stage_ready^, 1, MemoryOrder.Release)
                                    } else if scroll_step == 2 {
                                        report.after_small_scroll_reused = s_stats.reused
                                        report.after_small_scroll_created = s_stats.created
                                        report.after_small_scroll_removed = s_stats.removed
                                        atomic_store_ordered(stage_ready^, 2, MemoryOrder.Release)
                                    }
                                }
                                UiEvent.Resize(new_w, new_h) => {
                                    width = new_w
                                    height = new_h
                                    frame = compute_or_fallback(width, height, scroll_y, matches.len())
                                    scroll_y = frame.clamped_scroll_y
                                    let r_stats = viewport.sync(
                                        model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                        frame.first_visible,
                                        selected_match_pos,
                                        counters,
                                    )
                                    if !r_stats.stale_check_passed {
                                        stale_ok = false
                                    }
                                    status_bar_w.rows_alive = viewport.live_rows()
                                    let _ = model.render_chrome(chrome^, frame) + viewport.render_rows(frame)
                                    report.after_resize_live_rows = viewport.live_rows()
                                    atomic_store_ordered(stage_ready^, 3, MemoryOrder.Release)
                                }
                                UiEvent.ClickRow(cx, cy) => {
                                    let (hit_pos, hit_item) = viewport.hit_test_visible_rows(
                                        frame,
                                        cx,
                                        cy,
                                    )
                                    if hit_pos >= 0 {
                                        selected_match_pos = hit_pos
                                        selected_item_id = hit_item
                                        status_bar_w.selected_item = hit_item
                                        let _ = on_row_select(hit_pos, hit_item)
                                        let c_stats = viewport.sync(
                                            model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                            frame.first_visible,
                                            selected_match_pos,
                                            counters,
                                        )
                                        if !c_stats.stale_check_passed {
                                            stale_ok = false
                                        }
                                        let _ = model.render_chrome(chrome^, frame) + viewport.render_rows(frame)
                                    }
                                    atomic_store_ordered(stage_ready^, 6, MemoryOrder.Release)
                                }
                                UiEvent.SearchBatch(upd) => {
                                    frame = apply_search_update(
                                        upd,
                                        query_gen,
                                        stale_discarded~,
                                        matches~,
                                        searching~,
                                        width,
                                        height,
                                        scroll_y~,
                                    )
                                    let b_stats = viewport.sync(
                                        model.slice_window(matches^, frame.first_visible, frame.last_visible),
                                        frame.first_visible,
                                        selected_match_pos,
                                        counters,
                                    )
                                    if !b_stats.stale_check_passed {
                                        stale_ok = false
                                    }
                                }
                                UiEvent.CloseWindow() => {
                                    should_close = true
                                }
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

            report.stale_batches_discarded = stale_discarded
            report.clicked_match_pos = sel_log.last_match_pos.get()
            report.clicked_item_id = sel_log.last_item_id.get()
            report.click_callback_count = sel_log.clicks.get()
            report.stale_key_checks_ok = stale_ok
            // Exiting `w:` drops `viewport` (running `Drop` on all surviving RowWidgets in `pool`),
            // chrome `Widget@w` objects, and `(dyn Fn^)@w` closures.
        }

        // Now outside window scope `w:`: every single RowWidget MUST be destroyed!
        report.rows_created = counters.created_count()
        report.rows_destroyed = counters.destroyed_count()
    }

    report.tasks_started = metrics.started()
    report.tasks_finished = metrics.finished()
    report.tasks_cancelled = metrics.cancelled()
    return report
}
