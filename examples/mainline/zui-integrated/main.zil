// Headless end-to-end integration driver for the ZUI integrated application.
// Exercises standard ZUI widgets (`TextInputWidget`, `CheckboxWidget`,
// `ButtonWidget`, `ListViewWidget`, overlaid clipped `StatusBadgeWidget`),
// real row-data binding (`ListViewWidget.bind_rows` + `selected_item_id`),
// `ui_layout.layout_flex`, canonical `client_to_logical` shrunk-window pointer
// scaling, `serial @w {}` concurrent 10,000-item chunked search, live input
// interleaving during in-flight search, full 600x360 `Surface` software RGBA
// rasterization + Z-order/clip pixel verification, Tier-2 headless 600x360
// software rasterization latency (`headless_600x360_raster_p50_us`/`p95_us`,
// distinct from Tier-1 logical-only render and Tier-3 Win32 coalesced
// input-to-EndPaint latency), and deterministic teardown.

import std.io;
import std.string;
import std.ui_input as input;
import std.ui_widget as widget;
import app;

struct ChunkProgress {
    pub gen_first: i64,
    pub gen_close: i64,
    pub close_gen: u64,
}

enum QueuedUiOp {
    Resize(i64, i64),
    ClientPointer(app.ClientPointerEvent),
}

struct HeadlessReport {
    pub matches_unfiltered: i64,
    pub unfiltered_first_id: i64,
    pub unfiltered_second_id: i64,
    pub unfiltered_last_id: i64,
    pub matches_io_filtered: i64,
    pub io_first_id: i64,
    pub io_second_id: i64,
    pub io_last_id: i64,
    pub matches_after_clear: i64,
    pub selected_item_id_after_search42: i64,
    pub bound_label_ok: bool,
    pub bound_pixels_distinct_ok: bool,
    pub shrunk_clear_mapping_ok: bool,
    pub resize_race_ok: bool,
    pub interleaved_during_search: i64,
    pub frames_rasterized: i64,
    pub last_checksum: u64,
    pub zorder_clip_ok: bool,
    pub badge_clicks: i64,
    pub toggle_callbacks: i64,
    pub clear_callbacks: i64,
    pub stale_discarded: i64,
    pub stale_applied: i64,
    pub mounted: i64,
    pub unmounted: i64,
    pub lifecycle_balanced: bool,
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
    pub latency_samples: i64,
    pub latency_idle_samples: i64,
    pub latency_search_samples: i64,
    pub latency_non_600x360_samples: i64,
    pub latency_rejected_wrong_size: i64,
    pub headless_600x360_raster_p50_us: i64,
    pub headless_600x360_raster_p95_us: i64,
    pub dirty_frames: i64,
    pub paint_sort_runs: i64,
    pub dirty_pixel_match_ok: bool,
    pub full_600x360_raster_p50_us: i64,
    pub full_600x360_raster_p95_us: i64,
    pub dirty_600x360_raster_p50_us: i64,
    pub dirty_600x360_raster_p95_us: i64,
    pub visible_window_bounded: bool,
    pub status_code: i32,
}

fn run_headless_scenario() -> HeadlessReport {
    var report = HeadlessReport {
        matches_unfiltered: 0,
        unfiltered_first_id: -1,
        unfiltered_second_id: -1,
        unfiltered_last_id: -1,
        matches_io_filtered: 0,
        io_first_id: -1,
        io_second_id: -1,
        io_last_id: -1,
        matches_after_clear: 0,
        selected_item_id_after_search42: -1,
        bound_label_ok: false,
        bound_pixels_distinct_ok: false,
        shrunk_clear_mapping_ok: false,
        resize_race_ok: false,
        interleaved_during_search: 0,
        frames_rasterized: 0,
        last_checksum: 0u64,
        zorder_clip_ok: false,
        badge_clicks: 0,
        toggle_callbacks: 0,
        clear_callbacks: 0,
        stale_discarded: 0,
        stale_applied: 0,
        mounted: 0,
        unmounted: 0,
        lifecycle_balanced: false,
        tasks_started: 0,
        tasks_finished: 0,
        tasks_cancelled: 0,
        latency_samples: 0,
        latency_idle_samples: 0,
        latency_search_samples: 0,
        latency_non_600x360_samples: 0,
        latency_rejected_wrong_size: 0,
        headless_600x360_raster_p50_us: 0,
        headless_600x360_raster_p95_us: 0,
        dirty_frames: 0,
        paint_sort_runs: 0,
        dirty_pixel_match_ok: false,
        full_600x360_raster_p50_us: 0,
        full_600x360_raster_p95_us: 0,
        dirty_600x360_raster_p50_us: 0,
        dirty_600x360_raster_p95_us: 0,
        visible_window_bounded: false,
        status_code: 0,
    };

    app_scope: {
        let catalog = app.Catalog {
            items: app.build_catalog(app.dataset_size()),
        }@app_scope;

        w: {
            let actions = app.ActionBridge.new()@w;
            let metrics = app.SearchMetrics.new()@w;
            let progress = ChunkProgress { gen_first: 0, gen_close: 0, close_gen: 0u64 }@w;

            let on_toggle_io: (dyn Fn^() -> ())@w = (move () => {
                actions.filter_toggled = true;
                actions.toggle_callbacks += 1;
            })@w;
            let on_clear: (dyn Fn^() -> ())@w = (move () => {
                actions.clear_requested = true;
                actions.clear_callbacks += 1;
            })@w;
            let on_badge_click: (dyn Fn^() -> ())@w = (move () => {
                actions.badge_callbacks += 1;
            })@w;

            let search_input = widget.TextInputWidget::<@w>.new(app.id_search_input(), "", 64)@w;
            let io_filter = widget.CheckboxWidget::<@w>.with_callback(
                app.id_io_filter(),
                "Only [io]",
                false,
                on_toggle_io,
            )@w;
            let clear_button = widget.ButtonWidget::<@w>.with_callback(
                app.id_clear_button(),
                "Clear",
                on_clear,
            )@w;
            let list_view = widget.ListViewWidget::<@w>.new(app.id_list_view(), app.dataset_size(), 24)@w;
            let status_badge = app.StatusBadgeWidget::<@w>.with_callback(
                app.id_status_badge(),
                "10000 items",
                on_badge_click,
            )@w;
            let host = widget.WidgetHost::<@w>.new()@w;

            let ctrl = app.IntegratedApp::<@w>.new(
                catalog.items^,
                host,
                search_input,
                io_filter,
                clear_button,
                list_view,
                status_badge,
                actions,
                metrics,
                app.default_width(),
                app.default_height(),
            )@w;
            ctrl.latency.set_required_size(app.default_width(), app.default_height());

            let ok1 = host.mount_widget(search_input);
            let ok2 = host.mount_widget(io_filter);
            let ok3 = host.mount_widget(clear_button);
            let ok4 = host.mount_widget(list_view);
            let ok5 = host.mount_widget(status_badge);
            if !ok1 || !ok2 || !ok3 || !ok4 || !ok5 {
                report.status_code = 1;
                return report;
            }
            app.init_layout(ctrl, catalog.items^);
            let init_sum = app.paint_and_rasterize(ctrl);
            if init_sum == 0u64 || !ctrl.zorder_clip_ok {
                report.status_code = 2;
                return report;
            }

            let is_gen_active: (dyn Fn^(u64) -> bool)@w = (move (gen: u64) -> bool => {
                return ctrl.is_gen_active(gen);
            })@w;
            let on_chunk: (dyn Fn^(u64, app.SearchChunk, bool) -> bool)@w = (move (gen: u64, chunk: app.SearchChunk, done: bool) -> bool => {
                if gen == 1u64 {
                    progress.gen_first += 1;
                }
                if progress.close_gen > 0u64 && gen == progress.close_gen {
                    progress.gen_close += 1;
                }
                return app.apply_search_chunk(ctrl, gen, chunk, done);
            })@w;

            serial @w {
                search_loop: {
                    var active_search: Option<Task<@search_loop, bool>> = Option.None();

                    loop {
                        // 1. Z-order & clip pointer consistency check:
                        //    - Clicking visible badge probe hits StatusBadgeWidget (NOT ListViewWidget).
                        //    - Clicking clipped badge probe falls through to ListViewWidget.
                        let (bvx, bvy) = ctrl.badge_visible_probe();
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(bvx, bvy, 0), 0u64);
                        if status_badge.clicks != 1 || actions.badge_callbacks != 1 || list_view.selected != -1 {
                            report.status_code = 3;
                            break;
                        }
                        let (bcx, bcy) = ctrl.badge_clipped_probe();
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(bcx, bcy, 0), 0u64);
                        if status_badge.clicks != 1 || list_view.selected < 0 {
                            report.status_code = 4;
                            break;
                        }

                        // 2. Focus TextInputWidget and type `'4'` -> slow chunked search (gen=1, delay=4ms).
                        let (sx, sy) = ctrl.search_input_center();
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(sx, sy, 0), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerUp(sx, sy, 0), 0u64);
                        if !host.focus.is_focused(app.id_search_input()) {
                            report.status_code = 5;
                            break;
                        }

                        let step_four = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Char(52u8), input.Modifiers.none()),
                            4u64,
                        );
                        if !step_four.start_search || step_four.search_gen != 1u64 {
                            report.status_code = 6;
                            break;
                        }
                        app.cancel_active_search(active_search~);
                        let req_four = app.SearchRequest {
                            gen: step_four.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_four.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_four, catalog, is_gen_active, on_chunk, metrics, 500);
                        });

                        // Wait until chunk 1 of `"4"` search has applied while search stays in-flight.
                        while progress.gen_first == 0 && ctrl.searching {
                            yield_now();
                        }
                        if !ctrl.searching || !ctrl.zorder_clip_ok {
                            report.status_code = 7;
                            break;
                        }

                        // 3. Interleave live user inputs CONCURRENTLY while gen=1 search is actively running!
                        let (lx, ly) = ctrl.list_view_center();
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.Wheel(lx, ly, 48), 0u64);
                        // Tab: TextInput -> Checkbox -> Button -> ListView -> ArrowDown -> Tab back to TextInput
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.ArrowDown(), input.Modifiers.none()), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        if !host.focus.is_focused(app.id_search_input()) {
                            report.status_code = 8;
                            break;
                        }

                        // 4. Superseding typing `'2'` -> `"42"` (gen=2, fast), cancelling in-flight gen=1.
                        let step_two = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Char(50u8), input.Modifiers.none()),
                            0u64,
                        );
                        if !step_two.start_search || step_two.search_gen != 2u64 {
                            report.status_code = 9;
                            break;
                        }
                        app.cancel_active_search(active_search~);
                        let req_two = app.SearchRequest {
                            gen: step_two.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_two.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_two, catalog, is_gen_active, on_chunk, metrics, 500);
                        });

                        // Explicitly inject a stale gen=1 chunk to verify strict generation filtering.
                        var stale_ids: Vec<i64> = Vec.new();
                        var stale_labels: Vec<string.String> = Vec.new();
                        stale_ids.push(9999);
                        stale_labels.push(app.format_catalog_label(9999));
                        let stale_chunk = app.SearchChunk { ids: stale_ids, labels: stale_labels };
                        if app.apply_search_chunk(ctrl, 1u64, stale_chunk, false) {
                            ctrl.stale_applied += 1;
                        }

                        while ctrl.searching {
                            yield_now();
                        }
                        if !app.string_eq_bytes(search_input.text^, "42") || io_filter.checked {
                            report.status_code = 10;
                            break;
                        }
                        report.matches_unfiltered = ctrl.match_count();
                        if report.matches_unfiltered >= 2 {
                            report.unfiltered_first_id = ctrl.matches.at(0).*;
                            report.unfiltered_second_id = ctrl.matches.at(1).*;
                            report.unfiltered_last_id = ctrl.matches.at(report.matches_unfiltered - 1).*;
                        }

                        // Verify ListViewWidget bound real matched rows ("item_42 [io]"), renders pixels
                        // distinct from unbound `row_0` fallback, and clicking row 0 selects real item ID 42!
                        let bound_row0_label_ok = list_view.row_label_bytes(0) match {
                            Option.Some(b) => app.bytes_eq(b, "item_42 [io]"),
                            Option.None() => false,
                        };
                        let bound_row0_str_ok = list_view.row_label(0) match {
                            Option.Some(s) => app.bytes_eq(string.str_as_bytes(s), "item_42 [io]"),
                            Option.None() => false,
                        };
                        report.bound_label_ok = list_view.bound_row_count() == 111 && list_view.row_item_id(0) == 42 && list_view.row_item_id(1) == 420 && bound_row0_label_ok && bound_row0_str_ok;
                        report.bound_pixels_distinct_ok = app.bound_list_differs_from_unbound(ctrl);
                        if !report.bound_label_ok || !report.bound_pixels_distinct_ok {
                            report.status_code = 17;
                            break;
                        }
                        let mid_match_search42 = app.verify_dirty_matches_full_surface(ctrl);
                        let (r0x, r0y) = ctrl.list_row_center(0);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(r0x, r0y, 0), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerUp(r0x, r0y, 0), 0u64);
                        if list_view.selected_index() != 0 || list_view.selected_item_id() != 42 || ctrl.selected_item_id != 42 {
                            report.status_code = 18;
                            break;
                        }
                        report.selected_item_id_after_search42 = ctrl.selected_item_id;

                        // 5. Tab from ListViewWidget -> SearchInput -> CheckboxWidget + Space -> toggle "Only [io]" filter (gen=3).
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.KeyDown(input.KeyCode.Tab(), input.Modifiers.none()), 0u64);
                        if !host.focus.is_focused(app.id_io_filter()) {
                            report.status_code = 11;
                            break;
                        }
                        let step_io = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Space(), input.Modifiers.none()),
                            0u64,
                        );
                        if !step_io.start_search || !io_filter.checked {
                            report.status_code = 12;
                            break;
                        }
                        let mid_match_checkbox = app.verify_dirty_matches_full_surface(ctrl);
                        app.cancel_active_search(active_search~);
                        let req_io = app.SearchRequest {
                            gen: step_io.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_io.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_io, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while ctrl.searching {
                            yield_now();
                        }
                        report.matches_io_filtered = ctrl.match_count();
                        if report.matches_io_filtered >= 2 {
                            report.io_first_id = ctrl.matches.at(0).*;
                            report.io_second_id = ctrl.matches.at(1).*;
                            report.io_last_id = ctrl.matches.at(report.matches_io_filtered - 1).*;
                        }
                        let mid_match_io_results = app.verify_dirty_matches_full_surface(ctrl);

                        // 6. Shrunk Win32 client-area scaling & async resize-then-immediate-click
                        //    regressions: pause 600x360 latency sampling during ALL non-600x360
                        //    regression checks so `headless_600x360_raster_samples` stays pure 600x360.
                        ctrl.latency.set_enabled(false);
                        let (gzx, gzy) = app.client_to_logical(10, 20, 0, 200, 420, 260);
                        let (gzx2, gzy2) = app.client_to_logical(10, 20, 300, 0, 420, 260);
                        if gzx != 10 || gzy != 20 || gzx2 != 10 || gzy2 != 20 {
                            report.status_code = 19;
                            break;
                        }
                        let _ = app.resize_and_paint(ctrl, 300, 200);
                        if ctrl.width != 420 || ctrl.height != 260 || ctrl.surface.width != 420 || ctrl.surface.height != 260 {
                            report.status_code = 19;
                            break;
                        }
                        let raw_hits_filter_not_clear = ctrl.geom.io_filter.contains(262, 22) && !ctrl.geom.clear_button.contains(262, 22);
                        let (mapped_cx, mapped_cy) = app.client_to_logical(262, 22, 300, 200, ctrl.surface.width, ctrl.surface.height);
                        let mapped_hits_clear = mapped_cx == 367 && ctrl.geom.clear_button.contains(mapped_cx, mapped_cy);
                        let toggle_before_clear = actions.toggle_callbacks;
                        let clear_before_clear = actions.clear_callbacks;
                        let _ = app.dispatch_client_pointer_and_paint(
                            ctrl,
                            app.ClientPointerEvent {
                                kind: app.ClientPointerKind.Move(),
                                client_x: 262,
                                client_y: 22,
                                client_w: 300,
                                client_h: 200,
                            },
                            0u64,
                        );
                        let _ = app.dispatch_client_pointer_and_paint(
                            ctrl,
                            app.ClientPointerEvent {
                                kind: app.ClientPointerKind.Down(0),
                                client_x: 262,
                                client_y: 22,
                                client_w: 300,
                                client_h: 200,
                            },
                            0u64,
                        );
                        let step_clear = app.dispatch_client_pointer_and_paint(
                            ctrl,
                            app.ClientPointerEvent {
                                kind: app.ClientPointerKind.Up(0),
                                client_x: 262,
                                client_y: 22,
                                client_w: 300,
                                client_h: 200,
                            },
                            0u64,
                        );
                        report.shrunk_clear_mapping_ok = raw_hits_filter_not_clear && mapped_hits_clear && actions.clear_callbacks == clear_before_clear + 1 && actions.toggle_callbacks == toggle_before_clear && step_clear.start_search && !io_filter.checked && app.string_eq_bytes(search_input.text^, "");
                        if !report.shrunk_clear_mapping_ok {
                            report.status_code = 13;
                            break;
                        }
                        app.cancel_active_search(active_search~);
                        let req_shrunk_clear = app.SearchRequest {
                            gen: step_clear.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_clear.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_shrunk_clear, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while ctrl.searching {
                            yield_now();
                        }

                        // 6b. Exact resize-then-immediate-click async coordinate race regression:
                        //     Window is at 420x260 with query "7" and unchecked [io].
                        //     Without waiting for a new 600x360 frame (stale snapshot is 420x260),
                        //     enqueue FIFO [Resize(600, 360), ClientPointer Move/Down/Up(547, 28,
                        //     client_w=600, client_h=360)]. Converting inside the UI task against
                        //     `ctrl.surface` (600x360) maps to logical (547, 28) -> triggers "Clear"
                        //     (clearing query) and does NOT toggle "[io]" checkbox (whereas stale
                        //     420x260 conversion would map (547, 28) -> (383, 20) inside "[io]").
                        let (s420x, s420y) = ctrl.search_input_center();
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(s420x, s420y, 0), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerUp(s420x, s420y, 0), 0u64);
                        let step_seven = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Char(55u8), input.Modifiers.none()),
                            0u64,
                        );
                        if !step_seven.start_search || !app.string_eq_bytes(search_input.text^, "7") || io_filter.checked {
                            report.status_code = 20;
                            break;
                        }
                        app.cancel_active_search(active_search~);
                        let req_seven = app.SearchRequest {
                            gen: step_seven.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_seven.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_seven, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while ctrl.searching {
                            yield_now();
                        }

                        let stale_frame_w = ctrl.surface.width;
                        let stale_frame_h = ctrl.surface.height;
                        let geom_600 = app.compute_frame_geometry(600, 360);
                        let (stale_lx, stale_ly) = app.client_to_logical(547, 28, 600, 360, stale_frame_w, stale_frame_h);
                        let stale_would_hit_io = stale_frame_w == 420 && stale_frame_h == 260 && stale_lx == 383 && stale_ly == 20 && geom_600.io_filter.contains(stale_lx, stale_ly) && !geom_600.clear_button.contains(stale_lx, stale_ly);

                        let race_toggle_before = actions.toggle_callbacks;
                        let race_clear_before = actions.clear_callbacks;
                        var race_queue: Vec<QueuedUiOp> = Vec.new();
                        race_queue.push(QueuedUiOp.Resize(600, 360));
                        race_queue.push(QueuedUiOp.ClientPointer(app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Move(),
                            client_x: 547,
                            client_y: 28,
                            client_w: 600,
                            client_h: 360,
                        }));
                        race_queue.push(QueuedUiOp.ClientPointer(app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Down(0),
                            client_x: 547,
                            client_y: 28,
                            client_w: 600,
                            client_h: 360,
                        }));
                        race_queue.push(QueuedUiOp.ClientPointer(app.ClientPointerEvent {
                            kind: app.ClientPointerKind.Up(0),
                            client_x: 547,
                            client_y: 28,
                            client_w: 600,
                            client_h: 360,
                        }));

                        var race_mapped_exact = false;
                        var race_clear_started = false;
                        var race_clear_gen: u64 = 0u64;
                        var race_clear_delay: u64 = 0u64;
                        var q_idx: i64 = 0;
                        while q_idx < race_queue.len() {
                            let op = race_queue.at(q_idx).*;
                            op match {
                                QueuedUiOp.Resize(rw, rh) => {
                                    let _ = app.resize_and_paint(ctrl, rw, rh);
                                }
                                QueuedUiOp.ClientPointer(ptr_ev) => {
                                    let resolved = app.resolve_client_pointer(ctrl, ptr_ev);
                                    resolved match {
                                        input.InputEvent.PointerDown(rlx, rly, _) => {
                                            if rlx == 547 && rly == 28 {
                                                race_mapped_exact = true;
                                            }
                                        }
                                        _ => {}
                                    };
                                    let step = app.dispatch_client_pointer_and_paint(ctrl, ptr_ev, 0u64);
                                    if step.start_search {
                                        race_clear_started = true;
                                        race_clear_gen = step.search_gen;
                                        race_clear_delay = step.search_delay_ms;
                                    }
                                }
                            };
                            q_idx += 1;
                        }

                        report.resize_race_ok = stale_would_hit_io && race_mapped_exact && ctrl.surface.width == 600 && ctrl.surface.height == 360 && race_clear_started && actions.clear_callbacks == race_clear_before + 1 && actions.toggle_callbacks == race_toggle_before && !io_filter.checked && app.string_eq_bytes(search_input.text^, "");
                        if !report.resize_race_ok {
                            report.status_code = 20;
                            break;
                        }

                        // Re-enable 600x360 latency sampling now that standard 600x360 viewport is restored.
                        ctrl.latency.set_enabled(true);

                        app.cancel_active_search(active_search~);
                        let req_clear = app.SearchRequest {
                            gen: race_clear_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: race_clear_delay,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_clear, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while ctrl.searching {
                            yield_now();
                        }
                        report.matches_after_clear = ctrl.match_count();
                        let mid_match_reset = app.verify_dirty_matches_full_surface(ctrl);

                        // Verify Tab+Enter activation on Clear button works too.
                        let step_enter = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Enter(), input.Modifiers.none()),
                            0u64,
                        );
                        if !step_enter.start_search || actions.clear_callbacks < 3 {
                            report.status_code = 14;
                            break;
                        }
                        app.cancel_active_search(active_search~);
                        let req_enter = app.SearchRequest {
                            gen: step_enter.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_enter.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_enter, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while ctrl.searching {
                            yield_now();
                        }

                        // Wheel scroll 10,000-item ListViewWidget and check bounded visible window.
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.Wheel(lx, ly, 2400), 0u64);
                        let (vf, vl) = list_view.visible_window();
                        report.visible_window_bounded = list_view.scroll_offset() == 2400 && vf == 100 && (vl - vf) > 0 && (vl - vf) <= 15;

                        // Verify accumulated dirty-rect framebuffer matches a full repaint pixel-for-pixel
                        // across all intermediate changed frames (search, checkbox, filtered results, reset, scroll,
                        // hover-on, hover-off), and measure fair apples-to-apples 600x360 pure-raster latency.
                        let mid_match_scroll = app.verify_dirty_matches_full_surface(ctrl);
                        let fvd = app.measure_full_vs_dirty_600x360(ctrl);
                        report.dirty_pixel_match_ok = mid_match_search42 && mid_match_checkbox && mid_match_io_results && mid_match_reset && mid_match_scroll && fvd.pixel_match_ok;
                        report.full_600x360_raster_p50_us = fvd.full_p50_us;
                        report.full_600x360_raster_p95_us = fvd.full_p95_us;
                        report.dirty_600x360_raster_p50_us = fvd.dirty_p50_us;
                        report.dirty_600x360_raster_p95_us = fvd.dirty_p95_us;

                        // 7. Start slow `"9"` search (delay=10ms) and cancel mid-flight on close.
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerDown(sx, sy, 0), 0u64);
                        let _ = app.dispatch_and_paint(ctrl, input.InputEvent.PointerUp(sx, sy, 0), 0u64);
                        let step_nine = app.dispatch_and_paint(
                            ctrl,
                            input.InputEvent.KeyDown(input.KeyCode.Char(57u8), input.Modifiers.none()),
                            10u64,
                        );
                        if !step_nine.start_search {
                            report.status_code = 15;
                            break;
                        }
                        progress.close_gen = step_nine.search_gen;
                        app.cancel_active_search(active_search~);
                        let req_nine = app.SearchRequest {
                            gen: step_nine.search_gen,
                            query: ctrl.clone_query(),
                            only_io: ctrl.only_io(),
                            delay_ms: step_nine.search_delay_ms,
                        };
                        active_search = Option.Some(go@search_loop {
                            return app.run_chunked_search(req_nine, catalog, is_gen_active, on_chunk, metrics, 500);
                        });
                        while progress.gen_close == 0 && ctrl.searching {
                            yield_now();
                        }
                        if !ctrl.searching {
                            report.status_code = 16;
                            break;
                        }
                        app.begin_close(ctrl);
                        break;
                    }
                    app.cancel_active_search(active_search~)
                }
            }

            report.interleaved_during_search = ctrl.interleaved_inputs_during_search;
            report.frames_rasterized = ctrl.frames_rasterized;
            report.dirty_frames = ctrl.dirty_frames;
            report.paint_sort_runs = host.paint_sort_runs();
            report.last_checksum = app.surface_checksum(ctrl);
            report.zorder_clip_ok = ctrl.zorder_clip_ok;
            report.badge_clicks = status_badge.clicks;
            report.toggle_callbacks = actions.toggle_callbacks;
            report.clear_callbacks = actions.clear_callbacks;
            report.stale_discarded = ctrl.stale_discarded;
            report.stale_applied = ctrl.stale_applied;
            report.tasks_started = metrics.tasks_started;
            report.tasks_finished = metrics.tasks_finished;
            report.tasks_cancelled = metrics.tasks_cancelled;
            report.latency_samples = ctrl.latency.count();
            report.latency_idle_samples = ctrl.latency.samples_idle;
            report.latency_search_samples = ctrl.latency.samples_during_search;
            report.latency_non_600x360_samples = ctrl.latency.non_600x360_samples;
            report.latency_rejected_wrong_size = ctrl.latency.rejected_wrong_size;
            report.headless_600x360_raster_p50_us = ctrl.latency.p50_us();
            report.headless_600x360_raster_p95_us = ctrl.latency.p95_us();

            app.unmount_all(ctrl);
            report.mounted = host.lifecycle.mounted;
            report.unmounted = host.lifecycle.unmounted;
            report.lifecycle_balanced = host.lifecycle.is_balanced();
        }
    }

    return report;
}

fn main() -> i32 {
    let r = run_headless_scenario();
    if r.status_code != 0 { return r.status_code; }
    if r.matches_unfiltered != 111 { return 21; }
    if r.unfiltered_first_id != 42 || r.unfiltered_second_id != 420 || r.unfiltered_last_id != 4299 { return 22; }
    if r.matches_io_filtered != 28 { return 23; }
    if r.io_first_id != 42 || r.io_second_id != 422 || r.io_last_id != 4298 { return 24; }
    if r.matches_after_clear != 10000 { return 25; }
    if !r.bound_label_ok || !r.bound_pixels_distinct_ok || r.selected_item_id_after_search42 != 42 { return 36; }
    if !r.shrunk_clear_mapping_ok { return 37; }
    if !r.resize_race_ok { return 38; }
    if r.latency_non_600x360_samples != 0 || r.latency_rejected_wrong_size != 0 { return 39; }
    if r.interleaved_during_search < 3 { return 26; }
    if r.frames_rasterized < 10 || r.last_checksum == 0u64 { return 27; }
    if !r.zorder_clip_ok { return 28; }
    if r.badge_clicks != 1 || r.toggle_callbacks < 1 || r.clear_callbacks < 3 { return 29; }
    if r.stale_discarded < 1 || r.stale_applied != 0 { return 30; }
    if !r.visible_window_bounded { return 31; }
    if !r.lifecycle_balanced || r.mounted != 5 || r.unmounted != 5 { return 32; }
    if r.tasks_started < 6 || r.tasks_started != r.tasks_finished || r.tasks_cancelled < 2 { return 33; }
    if r.latency_samples < 10 || r.latency_idle_samples < 3 || r.latency_search_samples < 3 { return 34; }
    if r.headless_600x360_raster_p50_us < 0 || r.headless_600x360_raster_p95_us < r.headless_600x360_raster_p50_us { return 35; }
    if !r.dirty_pixel_match_ok || r.dirty_frames < 10 || r.paint_sort_runs != 1 { return 40; }

    let _ = io.print("ZUI_INTEGRATED_HEADLESS_OK matches_unfiltered=");
    let _ = io.print_i64(r.matches_unfiltered);
    let _ = io.print(" matches_io=");
    let _ = io.print_i64(r.matches_io_filtered);
    let _ = io.print(" matches_reset=");
    let _ = io.print_i64(r.matches_after_clear);
    let _ = io.print(" selected_item_id=");
    let _ = io.print_i64(r.selected_item_id_after_search42);
    let _ = io.print(" bound_rows_ok=1 shrunk_clear_ok=1 resize_race_ok=1 dirty_pixel_match_ok=1 non_600x360_samples=");
    let _ = io.print_i64(r.latency_non_600x360_samples);
    let _ = io.print(" interleaved=");
    let _ = io.print_i64(r.interleaved_during_search);
    let _ = io.print(" frames=");
    let _ = io.print_i64(r.frames_rasterized);
    let _ = io.print(" dirty_frames=");
    let _ = io.print_i64(r.dirty_frames);
    let _ = io.print(" paint_sort_runs=");
    let _ = io.print_i64(r.paint_sort_runs);
    let _ = io.print(" headless_600x360_raster_samples=");
    let _ = io.print_i64(r.latency_samples);
    let _ = io.print(" headless_600x360_raster_p50_us=");
    let _ = io.print_i64(r.headless_600x360_raster_p50_us);
    let _ = io.print(" headless_600x360_raster_p95_us=");
    let _ = io.print_i64(r.headless_600x360_raster_p95_us);
    let _ = io.print(" full_600x360_raster_p50_us=");
    let _ = io.print_i64(r.full_600x360_raster_p50_us);
    let _ = io.print(" full_600x360_raster_p95_us=");
    let _ = io.print_i64(r.full_600x360_raster_p95_us);
    let _ = io.print(" dirty_600x360_raster_p50_us=");
    let _ = io.print_i64(r.dirty_600x360_raster_p50_us);
    let _ = io.print(" dirty_600x360_raster_p95_us=");
    let _ = io.print_i64(r.dirty_600x360_raster_p95_us);
    let _ = io.print(" mounted=");
    let _ = io.print_i64(r.mounted);
    let _ = io.print(" unmounted=");
    let _ = io.print_i64(r.unmounted);
    let _ = io.print(" started=");
    let _ = io.print_i64(r.tasks_started);
    let _ = io.print(" finished=");
    let _ = io.print_i64(r.tasks_finished);
    let _ = io.print(" cancelled=");
    let _ = io.println_i64(r.tasks_cancelled);
    return 0;
}
