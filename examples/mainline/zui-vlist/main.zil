// Headless CI driver for the ZIL 0.10 Virtual List with Async Search application.
// Compiles and runs natively on Linux and Windows with zero platform GUI headers.
// Exits 0 when every virtualization, async search superseding, callback dispatch,
// and mid-search close leak-freedom invariant holds; returns a distinct non-zero
// exit code on any failure.

import event_loop

fn main() -> i32 {
    let r = event_loop.run_scripted_scenario()

    // 1. Initial 10,000-item render: only visible viewport rows (~16) materialized!
    if r.initial_matches != 10000 { return 11 }
    if r.initial_live_rows != 16 { return 12 }
    if !r.chrome_render_nonzero { return 13 }
    if !r.chrome_hit_test_ok { return 14 }

    // 2. Scroll down 5,000px: viewport window shifts to row 166.., off-screen rows destroyed,
    //    scrollbar thumb moves downward, and live rows remain bounded (<= 20 out of 10,000).
    if r.after_scroll_first_visible != 166 { return 21 }
    if r.after_scroll_live_rows < 16 || r.after_scroll_live_rows > 20 { return 22 }
    if r.after_scroll_destroyed < 16 { return 23 }
    if r.after_scroll_thumb_y <= r.initial_thumb_y { return 27 }

    // 2b. Small incremental scroll (150px = 5 rows): overlapping rows reused in-place!
    if r.after_small_scroll_removed != 5 { return 24 }
    if r.after_small_scroll_created != 5 { return 25 }
    if r.after_small_scroll_reused < 11 { return 26 }

    // 3. Resize to 960x620: viewport grows to show ~18-19 rows.
    if r.after_resize_live_rows <= 16 || r.after_resize_live_rows > 22 { return 31 }

    // 4. Rapid typing (`"item_4"` superseded mid-flight by `"item_42"`):
    //    Exact matches for `"item_42"` in 0..10000: 42, 420..429, 4200..4299 => 111 items.
    if r.final_search_matches != 111 { return 41 }
    if r.final_search_first_id != 42 { return 42 }
    if r.final_search_second_id != 420 { return 43 }
    if r.final_search_last_id != 4299 { return 44 }
    if r.final_search_live_rows < 16 || r.final_search_live_rows > 22 { return 45 }
    if r.stale_batches_discarded < 1 { return 46 }

    // 5. Click visible row 1 (`item_420`) through `RowWidget.hit_test` + `(dyn Fn^)@w`.
    if r.click_callback_count != 1 { return 51 }
    if r.clicked_match_pos != 1 { return 52 }
    if r.clicked_item_id != 420 { return 53 }

    // 6. Mid-flight `"item_9"` search cancelled by `CloseWindow` + full scope teardown:
    //    Zero leaked widgets (`rows_created == rows_destroyed`), zero hanging tasks,
    //    both `"item_4"` (superseded) and `"item_9"` (closed mid-flight) cancelled cleanly,
    //    and every generational stale-key check passed.
    if !r.stale_key_checks_ok { return 61 }
    if r.rows_created < 40 { return 62 }
    if r.rows_created != r.rows_destroyed { return 63 }
    if r.tasks_started != 3 { return 64 }
    if r.tasks_started != r.tasks_finished { return 65 }
    if r.tasks_cancelled < 2 { return 66 }

    return 0
}
