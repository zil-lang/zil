// Deterministic virtual-list layout geometry built on `std.ui_layout`.
//
// Splits the window vertically into:
//   - Top search bar (query input + status badge)
//   - Virtualized list viewport + proportional scrollbar
//   - Bottom status footer
// and computes the exact visible `[first_visible, last_visible)` slice for
// any scroll offset and matched item count.

import std.ui_layout;

pub fn row_height() -> i64 { return 30; }
pub fn search_bar_height() -> i64 { return 44; }
pub fn footer_height() -> i64 { return 28; }
pub fn scrollbar_width() -> i64 { return 14; }
pub fn status_badge_width() -> i64 { return 180; }
pub fn layout_gap() -> i64 { return 4; }

pub struct FrameLayout {
    pub window: ui_layout.Rect,
    pub search_bar: ui_layout.Rect,
    pub query_box: ui_layout.Rect,
    pub status_badge: ui_layout.Rect,
    pub body: ui_layout.Rect,
    pub list_viewport: ui_layout.Rect,
    pub scrollbar_track: ui_layout.Rect,
    pub scrollbar_thumb: ui_layout.Rect,
    pub footer_bar: ui_layout.Rect,
    pub row_height: i64,
    pub total_items: i64,
    pub max_scroll_y: i64,
    pub clamped_scroll_y: i64,
    pub first_visible: i64,
    pub last_visible: i64,
}

fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo { return lo; }
    if value > hi { return hi; }
    return value;
}

fn empty_rect() -> ui_layout.Rect {
    return ui_layout.Rect { x: 0, y: 0, width: 0, height: 0 };
}

pub fn compute(width: i64, height: i64, scroll_y: i64, total_items: i64) -> FrameLayout!ui_layout.Error {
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
        content_height - list_viewport.height
    } else {
        0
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

pub fn visible_count(frame: FrameLayout^) -> i64 {
    return frame.last_visible - frame.first_visible;
}

pub fn row_rect(frame: FrameLayout^, match_pos: i64) -> ui_layout.Rect {
    let row_y = frame.list_viewport.y + match_pos * frame.row_height - frame.clamped_scroll_y;
    return ui_layout.Rect {
        x: frame.list_viewport.x,
        y: row_y,
        width: frame.list_viewport.width,
        height: frame.row_height,
    };
}

pub fn hit_test_row(frame: FrameLayout^, x: i64, y: i64) -> i64 {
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
