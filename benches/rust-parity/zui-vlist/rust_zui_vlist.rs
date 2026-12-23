// Idiomatic zero-dependency Rust counterpart to `examples/mainline/zui-vlist/`.
//
// Implements the exact same specification:
// - 10,000 generated `CatalogItem`s (`item_0 [ui]`, `item_1 [net]`, `item_2 [io]`, `item_3 [sys]`, ...)
// - Deterministic flex/track layout (`FrameLayout`) with proportional scrollbar & hit testing
// - Virtualized bounded `SlotPool<RowWidget<'c>>` viewport with generational invalidation & Drop counters
// - Dynamic `Vec<Box<dyn Widget>>` chrome widgets (`SearchBarWidget`, `StatusBarWidget`)
// - Chunked async search (500 items/chunk, `Arc<AtomicU64>` generation,
//   `Arc<AtomicBool>` shutdown/cancel, `mpsc::channel`, cooperative cancellation)
//   with two selectable pure-`std` worker strategies:
//     --worker-mode spawn       Spawn a new OS thread per search (default)
//     --worker-mode persistent  Reuse one persistent background worker thread + request queue
// - Modes:
//     --smoke                   Full scripted interactive verification scenario (default)
//     --bench [N]               Repeatable micro-latency & 10k async search benchmark (default N=50)

use std::cell::Cell;
use std::env;
use std::fs;
use std::process;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const DATASET_SIZE: i64 = 10_000;
const SEARCH_CHUNK_SIZE: usize = 500;
const ROW_HEIGHT: i64 = 30;
const SEARCH_BAR_HEIGHT: i64 = 44;
const FOOTER_HEIGHT: i64 = 28;
const SCROLLBAR_WIDTH: i64 = 14;
const STATUS_BADGE_WIDTH: i64 = 180;
const LAYOUT_GAP: i64 = 4;

// ---------------------------------------------------------------------------
// Deterministic Layout Engine (exact port of `std.ui_layout` + `layout.zil`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rect {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
}

#[derive(Clone, Copy, Debug)]
struct Track {
    min: i64,
    max: i64,
    flex: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutError {
    Invalid,
    Space,
    Output,
}

#[inline]
fn rect_valid(r: Rect) -> bool {
    r.x >= -2_147_483_648
        && r.x <= 2_147_483_647
        && r.y >= -2_147_483_648
        && r.y <= 2_147_483_647
        && r.width >= 0
        && r.width <= 2_147_483_647
        && r.height >= 0
        && r.height <= 2_147_483_647
        && r.x + r.width <= 2_147_483_647
        && r.y + r.height <= 2_147_483_647
}

#[inline]
fn rect_contains(r: Rect, x: i64, y: i64) -> bool {
    rect_valid(r) && x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn growth(tracks: &[Track], level: i64, limit: i64) -> i64 {
    let mut total: i64 = 0;
    for track in tracks {
        if track.flex {
            let amount = (track.max - track.min).min(level);
            if amount > limit - total {
                return limit + 1;
            }
            total += amount;
        }
    }
    total
}

fn arrange(
    bounds: Rect,
    tracks: &[Track],
    gap: i64,
    output: &mut [Rect],
    vertical: bool,
) -> Result<(), LayoutError> {
    if !rect_valid(bounds) || gap < 0 || gap > 2_147_483_647 {
        return Err(LayoutError::Invalid);
    }
    if output.len() != tracks.len() {
        return Err(LayoutError::Output);
    }
    let count = tracks.len() as i64;
    if count == 0 {
        return Ok(());
    }
    let mut available = if vertical { bounds.height } else { bounds.width };
    if count > 1 {
        if gap > available / (count - 1) {
            return Err(LayoutError::Space);
        }
        available -= (count - 1) * gap;
    }
    let mut minimum: i64 = 0;
    for track in tracks {
        if track.min < 0 || track.max < track.min || track.max > 2_147_483_647 {
            return Err(LayoutError::Invalid);
        }
        if track.min > available - minimum {
            return Err(LayoutError::Space);
        }
        minimum += track.min;
    }
    let spare = available - minimum;
    let mut low: i64 = 0;
    let mut high = spare;
    while low < high {
        let mid = low + (high - low + 1) / 2;
        if growth(tracks, mid, spare) <= spare {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut remaining = spare - growth(tracks, low, spare);
    let mut offset: i64 = 0;
    for (i, track) in tracks.iter().enumerate() {
        let mut extent = track.min;
        if track.flex {
            extent += (track.max - track.min).min(low);
            if remaining > 0 && extent < track.max {
                extent += 1;
                remaining -= 1;
            }
        }
        output[i] = if vertical {
            Rect {
                x: bounds.x,
                y: bounds.y + offset,
                width: bounds.width,
                height: extent,
            }
        } else {
            Rect {
                x: bounds.x + offset,
                y: bounds.y,
                width: extent,
                height: bounds.height,
            }
        };
        offset += extent;
        if (i as i64) < count - 1 {
            offset += gap;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
struct FrameLayout {
    window: Rect,
    search_bar: Rect,
    #[allow(dead_code)]
    query_box: Rect,
    #[allow(dead_code)]
    status_badge: Rect,
    #[allow(dead_code)]
    body: Rect,
    list_viewport: Rect,
    #[allow(dead_code)]
    scrollbar_track: Rect,
    scrollbar_thumb: Rect,
    footer_bar: Rect,
    row_height: i64,
    #[allow(dead_code)]
    total_items: i64,
    #[allow(dead_code)]
    max_scroll_y: i64,
    clamped_scroll_y: i64,
    first_visible: i64,
    last_visible: i64,
}

#[inline]
fn clamp_i64(value: i64, lo: i64, hi: i64) -> i64 {
    if value < lo {
        lo
    } else if value > hi {
        hi
    } else {
        value
    }
}

fn compute_layout(
    width: i64,
    height: i64,
    scroll_y: i64,
    total_items: i64,
) -> Result<FrameLayout, LayoutError> {
    let window = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let gap = LAYOUT_GAP;
    let rh = ROW_HEIGHT;

    let v_tracks = [
        Track {
            min: SEARCH_BAR_HEIGHT,
            max: SEARCH_BAR_HEIGHT,
            flex: false,
        },
        Track {
            min: rh,
            max: 2_147_483_647,
            flex: true,
        },
        Track {
            min: FOOTER_HEIGHT,
            max: FOOTER_HEIGHT,
            flex: false,
        },
    ];
    let mut v_rects = [Rect::default(); 3];
    arrange(window, &v_tracks, gap, &mut v_rects, true)?;

    let search_bar = v_rects[0];
    let body = v_rects[1];
    let footer_bar = v_rects[2];

    let sb_tracks = [
        Track {
            min: 64,
            max: 2_147_483_647,
            flex: true,
        },
        Track {
            min: STATUS_BADGE_WIDTH,
            max: STATUS_BADGE_WIDTH,
            flex: false,
        },
    ];
    let mut sb_rects = [Rect::default(); 2];
    arrange(search_bar, &sb_tracks, gap, &mut sb_rects, false)?;
    let query_box = sb_rects[0];
    let status_badge = sb_rects[1];

    let body_tracks = [
        Track {
            min: 64,
            max: 2_147_483_647,
            flex: true,
        },
        Track {
            min: SCROLLBAR_WIDTH,
            max: SCROLLBAR_WIDTH,
            flex: false,
        },
    ];
    let mut body_rects = [Rect::default(); 2];
    arrange(body, &body_tracks, gap, &mut body_rects, false)?;
    let list_viewport = body_rects[0];
    let scrollbar_track = body_rects[1];

    let safe_total = total_items.max(0);
    let content_height = safe_total * rh;
    let max_scroll_y = if content_height > list_viewport.height {
        content_height - list_viewport.height
    } else {
        0
    };
    let clamped_scroll_y = clamp_i64(scroll_y, 0, max_scroll_y);

    let (first_visible, last_visible) = if safe_total > 0 && list_viewport.height > 0 {
        let first = clamp_i64(clamped_scroll_y / rh, 0, safe_total);
        let end_px = clamped_scroll_y + list_viewport.height;
        let last = clamp_i64((end_px + rh - 1) / rh, first, safe_total);
        (first, last)
    } else {
        (0, 0)
    };

    let mut scrollbar_thumb = scrollbar_track;
    if content_height > list_viewport.height && max_scroll_y > 0 && scrollbar_track.height > 0 {
        let raw_h = (scrollbar_track.height * list_viewport.height) / content_height;
        let min_h = scrollbar_track.height.min(24);
        let thumb_h = clamp_i64(raw_h, min_h, scrollbar_track.height);
        let travel = scrollbar_track.height - thumb_h;
        let thumb_offset = (travel * clamped_scroll_y) / max_scroll_y;
        scrollbar_thumb = Rect {
            x: scrollbar_track.x,
            y: scrollbar_track.y + thumb_offset,
            width: scrollbar_track.width,
            height: thumb_h,
        };
    }

    Ok(FrameLayout {
        window,
        search_bar,
        query_box,
        status_badge,
        body,
        list_viewport,
        scrollbar_track,
        scrollbar_thumb,
        footer_bar,
        row_height: rh,
        total_items: safe_total,
        max_scroll_y,
        clamped_scroll_y,
        first_visible,
        last_visible,
    })
}

fn compute_or_fallback(width: i64, height: i64, scroll_y: i64, total: i64) -> FrameLayout {
    let safe_w = width.max(280);
    let safe_h = height.max(160);
    compute_layout(safe_w, safe_h, scroll_y, total)
        .unwrap_or_else(|_| compute_layout(800, 560, 0, 0).expect("800x560 layout is always valid"))
}

#[inline]
fn row_rect(frame: &FrameLayout, match_pos: i64) -> Rect {
    let row_y = frame.list_viewport.y + match_pos * frame.row_height - frame.clamped_scroll_y;
    Rect {
        x: frame.list_viewport.x,
        y: row_y,
        width: frame.list_viewport.width,
        height: frame.row_height,
    }
}

#[inline]
fn hit_test_row(frame: &FrameLayout, x: i64, y: i64) -> i64 {
    if !rect_contains(frame.list_viewport, x, y) {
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
    pos
}

// ---------------------------------------------------------------------------
// Data Model, Generational SlotPool, Widgets, and Virtualized Viewport
// ---------------------------------------------------------------------------

struct CatalogItem {
    id: i64,
    #[allow(dead_code)]
    category: i32,
    #[allow(dead_code)]
    priority: i32,
    label: String,
}

fn build_catalog(count: i64) -> Vec<CatalogItem> {
    let mut items = Vec::with_capacity(count as usize);
    for i in 0..count {
        let cat = (i % 4) as i32;
        let prio = (i % 5) as i32;
        let tag = match cat {
            0 => " [ui]",
            1 => " [net]",
            2 => " [io]",
            _ => " [sys]",
        };
        let mut label = String::with_capacity(24);
        label.push_str("item_");
        label.push_str(&i.to_string());
        label.push_str(tag);
        items.push(CatalogItem {
            id: i,
            category: cat,
            priority: prio,
            label,
        });
    }
    items
}

struct RowCounters {
    created: AtomicI64,
    destroyed: AtomicI64,
}

impl RowCounters {
    fn new() -> Self {
        Self {
            created: AtomicI64::new(0),
            destroyed: AtomicI64::new(0),
        }
    }

    fn created_count(&self) -> i64 {
        self.created.load(Ordering::Acquire)
    }

    fn destroyed_count(&self) -> i64 {
        self.destroyed.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy)]
struct ChromeSummary {
    query_len: i64,
    match_count: i64,
    searching: bool,
    query_gen: u64,
    rows_alive: i64,
    selected_item_id: i64,
    frame: FrameLayout,
}

trait Widget {
    fn render(&self, bounds: Rect) -> i64;
    fn hit_test(&self, bounds: Rect, x: i64, y: i64) -> bool;
    #[allow(dead_code)]
    fn kind_id(&self) -> i32;
    fn sync_from_summary(&mut self, _summary: &ChromeSummary) {}
}

struct RowWidget<'c> {
    item_index: i64,
    match_pos: i64,
    selected: bool,
    counters: &'c RowCounters,
}

impl<'c> RowWidget<'c> {
    fn create(item_index: i64, match_pos: i64, selected: bool, counters: &'c RowCounters) -> Self {
        counters.created.fetch_add(1, Ordering::AcqRel);
        Self {
            item_index,
            match_pos,
            selected,
            counters,
        }
    }
}

impl<'c> Drop for RowWidget<'c> {
    fn drop(&mut self) {
        self.counters.destroyed.fetch_add(1, Ordering::AcqRel);
    }
}

impl<'c> Widget for RowWidget<'c> {
    fn render(&self, bounds: Rect) -> i64 {
        let sel_bit = if self.selected { 1 } else { 0 };
        self.item_index * 31 + self.match_pos * 7 + bounds.y + sel_bit
    }

    fn hit_test(&self, bounds: Rect, x: i64, y: i64) -> bool {
        rect_contains(bounds, x, y)
    }

    fn kind_id(&self) -> i32 {
        3
    }
}

struct SearchBarWidget {
    query_len: i64,
    match_count: i64,
    searching: bool,
    query_gen: u64,
}

impl Widget for SearchBarWidget {
    fn render(&self, bounds: Rect) -> i64 {
        let busy = if self.searching { 1 } else { 0 };
        bounds.width
            + bounds.height
            + self.query_len * 13
            + self.match_count
            + busy
            + (self.query_gen as i64)
    }

    fn hit_test(&self, bounds: Rect, x: i64, y: i64) -> bool {
        rect_contains(bounds, x, y)
    }

    fn kind_id(&self) -> i32 {
        1
    }

    fn sync_from_summary(&mut self, summary: &ChromeSummary) {
        self.query_len = summary.query_len;
        self.match_count = summary.match_count;
        self.searching = summary.searching;
        self.query_gen = summary.query_gen;
    }
}

struct StatusBarWidget {
    rows_alive: i64,
    total_matches: i64,
    selected_item: i64,
    query_gen: u64,
}

impl Widget for StatusBarWidget {
    fn render(&self, bounds: Rect) -> i64 {
        bounds.y
            + self.rows_alive * 17
            + self.total_matches
            + self.selected_item
            + (self.query_gen as i64)
    }

    fn hit_test(&self, bounds: Rect, x: i64, y: i64) -> bool {
        rect_contains(bounds, x, y)
    }

    fn kind_id(&self) -> i32 {
        2
    }

    fn sync_from_summary(&mut self, summary: &ChromeSummary) {
        self.rows_alive = summary.rows_alive;
        self.total_matches = summary.match_count;
        self.selected_item = summary.selected_item_id;
        self.query_gen = summary.query_gen;
    }
}

// Generational arena matching ZIL's built-in `Pool<T>` and `Key<@p>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlotKey {
    index: usize,
    generation: u64,
}

struct SlotEntry<T> {
    generation: u64,
    value: Option<T>,
}

struct SlotPool<T> {
    slots: Vec<SlotEntry<T>>,
    free_list: Vec<usize>,
    len: usize,
}

impl<T> SlotPool<T> {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
            len: 0,
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn put(&mut self, value: T) -> SlotKey {
        self.len += 1;
        if let Some(index) = self.free_list.pop() {
            let entry = &mut self.slots[index];
            entry.value = Some(value);
            SlotKey {
                index,
                generation: entry.generation,
            }
        } else {
            let index = self.slots.len();
            self.slots.push(SlotEntry {
                generation: 1,
                value: Some(value),
            });
            SlotKey {
                index,
                generation: 1,
            }
        }
    }

    fn get(&self, key: SlotKey) -> Option<&T> {
        let entry = self.slots.get(key.index)?;
        if entry.generation == key.generation {
            entry.value.as_ref()
        } else {
            None
        }
    }

    fn get_mut(&mut self, key: SlotKey) -> Option<&mut T> {
        let entry = self.slots.get_mut(key.index)?;
        if entry.generation == key.generation {
            entry.value.as_mut()
        } else {
            None
        }
    }

    fn remove(&mut self, key: SlotKey) -> Option<T> {
        let entry = self.slots.get_mut(key.index)?;
        if entry.generation != key.generation {
            return None;
        }
        let removed = entry.value.take()?;
        entry.generation = entry.generation.wrapping_add(1);
        self.free_list.push(key.index);
        self.len -= 1;
        Some(removed)
    }
}

#[derive(Clone, Copy)]
struct VisibleSlot {
    match_pos: i64,
    item_index: i64,
    key: SlotKey,
}

#[derive(Clone, Copy)]
struct SyncStats {
    removed: i64,
    created: i64,
    reused: i64,
    stale_check_passed: bool,
}

impl SyncStats {
    fn empty() -> Self {
        Self {
            removed: 0,
            created: 0,
            reused: 0,
            stale_check_passed: true,
        }
    }
}

struct VisibleRowDisplay {
    #[allow(dead_code)]
    match_pos: i64,
    #[allow(dead_code)]
    item_index: i64,
    #[allow(dead_code)]
    selected: bool,
    #[allow(dead_code)]
    bounds: Rect,
    label: String,
}

struct Viewport<'c> {
    pool: SlotPool<RowWidget<'c>>,
    visible: Vec<VisibleSlot>,
}

impl<'c> Viewport<'c> {
    fn new() -> Self {
        Self {
            pool: SlotPool::new(),
            visible: Vec::new(),
        }
    }

    fn live_rows(&self) -> i64 {
        self.pool.len() as i64
    }

    fn sync(
        &mut self,
        window_items: &[i64],
        first_visible: i64,
        selected_match_pos: i64,
        counters: &'c RowCounters,
    ) -> SyncStats {
        let last_visible = first_visible + window_items.len() as i64;
        let mut removed: i64 = 0;
        let mut created: i64 = 0;
        let mut reused: i64 = 0;
        let mut stale_ok = true;

        let mut old_visible = std::mem::take(&mut self.visible);
        let mut kept: Vec<VisibleSlot> = Vec::with_capacity(old_visible.len());
        while let Some(slot) = old_visible.pop() {
            let in_range = slot.match_pos >= first_visible && slot.match_pos < last_visible;
            let still_same = if in_range {
                let offset = (slot.match_pos - first_visible) as usize;
                window_items[offset] == slot.item_index
            } else {
                false
            };
            if still_same {
                let is_sel = slot.match_pos == selected_match_pos;
                if let Some(rw) = self.pool.get_mut(slot.key) {
                    rw.selected = is_sel;
                }
                kept.push(slot);
                reused += 1;
            } else {
                if self.pool.remove(slot.key).is_some() {
                    removed += 1;
                }
                if self.pool.get(slot.key).is_some() {
                    stale_ok = false;
                }
            }
        }

        let mut next_visible = Vec::with_capacity(window_items.len());
        for (offset, &item_idx) in window_items.iter().enumerate() {
            let pos = first_visible + offset as i64;
            let mut found_existing = false;
            let mut rest = Vec::with_capacity(kept.len());
            while let Some(candidate) = kept.pop() {
                if !found_existing && candidate.match_pos == pos && candidate.item_index == item_idx
                {
                    next_visible.push(candidate);
                    found_existing = true;
                } else {
                    rest.push(candidate);
                }
            }
            kept = rest;
            if !found_existing {
                let is_sel = pos == selected_match_pos;
                let key = self
                    .pool
                    .put(RowWidget::create(item_idx, pos, is_sel, counters));
                next_visible.push(VisibleSlot {
                    match_pos: pos,
                    item_index: item_idx,
                    key,
                });
                created += 1;
            }
        }

        self.visible = next_visible;
        SyncStats {
            removed,
            created,
            reused,
            stale_check_passed: stale_ok,
        }
    }

    fn render_rows(&self, frame: &FrameLayout) -> i64 {
        let mut checksum: i64 = 0;
        for slot in &self.visible {
            let bounds = row_rect(frame, slot.match_pos);
            if let Some(rw) = self.pool.get(slot.key) {
                checksum += rw.render(bounds);
            }
        }
        checksum
    }

    fn hit_test_visible_rows(&self, frame: &FrameLayout, x: i64, y: i64) -> (i64, i64) {
        if !rect_contains(frame.list_viewport, x, y) {
            return (-1, -1);
        }
        for slot in &self.visible {
            let bounds = row_rect(frame, slot.match_pos);
            if let Some(rw) = self.pool.get(slot.key) {
                if rw.hit_test(bounds, x, y) {
                    return (slot.match_pos, slot.item_index);
                }
            }
        }
        (-1, -1)
    }

    fn snapshot_visible_rows(
        &self,
        items: &[CatalogItem],
        frame: &FrameLayout,
    ) -> Vec<VisibleRowDisplay> {
        let mut out = Vec::with_capacity(self.visible.len());
        for slot in &self.visible {
            if let Some(rw) = self.pool.get(slot.key) {
                let bounds = row_rect(frame, rw.match_pos);
                let label = if rw.item_index >= 0 && (rw.item_index as usize) < items.len() {
                    items[rw.item_index as usize].label.clone()
                } else {
                    "<invalid>".to_string()
                };
                out.push(VisibleRowDisplay {
                    match_pos: rw.match_pos,
                    item_index: rw.item_index,
                    selected: rw.selected,
                    bounds,
                    label,
                });
            }
        }
        out
    }
}

fn sync_chrome(summary: &ChromeSummary, chrome: &mut [Box<dyn Widget>]) -> i64 {
    for w in chrome.iter_mut() {
        w.sync_from_summary(summary);
    }
    let mut checksum: i64 = 0;
    if let Some(sb) = chrome.first() {
        checksum += sb.render(summary.frame.search_bar);
    }
    if let Some(st) = chrome.get(1) {
        checksum += st.render(summary.frame.footer_bar);
    }
    checksum
}

// ---------------------------------------------------------------------------
// Chunked Async Search Engine (exact port of `search.zil`)
// ---------------------------------------------------------------------------

struct SearchUpdate {
    gen: u64,
    #[allow(dead_code)]
    scanned: i64,
    #[allow(dead_code)]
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
    fn new() -> Self {
        Self {
            tasks_started: AtomicI64::new(0),
            tasks_finished: AtomicI64::new(0),
            tasks_cancelled: AtomicI64::new(0),
        }
    }

    fn started(&self) -> i64 {
        self.tasks_started.load(Ordering::Acquire)
    }

    fn finished(&self) -> i64 {
        self.tasks_finished.load(Ordering::Acquire)
    }

    fn cancelled(&self) -> i64 {
        self.tasks_cancelled.load(Ordering::Acquire)
    }
}

#[inline]
fn is_all_ascii_digits(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(|&b| b.is_ascii_digit())
}

#[inline]
fn has_item_prefix_digits(label_bytes: &[u8], digits: &[u8]) -> bool {
    label_bytes.len() >= 5 + digits.len()
        && &label_bytes[0..5] == b"item_"
        && &label_bytes[5..5 + digits.len()] == digits
}

#[inline]
fn matches_query(item: &CatalogItem, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let q_bytes = query.as_bytes();
    if is_all_ascii_digits(q_bytes) {
        return has_item_prefix_digits(item.label.as_bytes(), q_bytes);
    }
    item.label.contains(query)
}

fn filter_all_sync(items: &[CatalogItem], query: &str) -> Vec<i64> {
    if query.is_empty() {
        return items.iter().map(|it| it.id).collect();
    }
    items
        .iter()
        .filter(|it| matches_query(it, query))
        .map(|it| it.id)
        .collect()
}

struct TaskGuard<'a> {
    metrics: &'a SearchMetrics,
    cancel_flag: &'a AtomicBool,
    aborted: bool,
    completed: bool,
}

impl<'a> Drop for TaskGuard<'a> {
    fn drop(&mut self) {
        if !self.completed && (self.aborted || self.cancel_flag.load(Ordering::Acquire)) {
            self.metrics.tasks_cancelled.fetch_add(1, Ordering::AcqRel);
        }
        self.metrics.tasks_finished.fetch_add(1, Ordering::AcqRel);
    }
}

fn should_abort(
    gen: u64,
    active_gen: &AtomicU64,
    shutdown_flag: &AtomicBool,
    cancel_flag: &AtomicBool,
) -> bool {
    cancel_flag.load(Ordering::Acquire)
        || shutdown_flag.load(Ordering::Acquire)
        || active_gen.load(Ordering::Acquire) != gen
}

#[allow(clippy::too_many_arguments)]
fn run_chunked_search<F>(
    gen: u64,
    query: String,
    items: Arc<Vec<CatalogItem>>,
    active_gen: Arc<AtomicU64>,
    shutdown_flag: Arc<AtomicBool>,
    cancel_flag: Arc<AtomicBool>,
    metrics: Arc<SearchMetrics>,
    chunk_size: usize,
    chunk_delay_ms: u64,
    send_update: F,
) -> bool
where
    F: Fn(SearchUpdate) -> bool,
{
    metrics.tasks_started.fetch_add(1, Ordering::AcqRel);
    let mut guard = TaskGuard {
        metrics: &metrics,
        cancel_flag: &cancel_flag,
        aborted: false,
        completed: false,
    };

    let total = items.len();
    let step = if chunk_size > 0 { chunk_size } else { SEARCH_CHUNK_SIZE };
    let mut cursor = 0usize;

    while cursor < total {
        if should_abort(gen, &active_gen, &shutdown_flag, &cancel_flag) {
            guard.aborted = true;
            return false;
        }

        let end = (cursor + step).min(total);
        let mut batch = Vec::new();
        for item in &items[cursor..end] {
            if matches_query(item, &query) {
                batch.push(item.id);
            }
        }

        if should_abort(gen, &active_gen, &shutdown_flag, &cancel_flag) {
            guard.aborted = true;
            return false;
        }

        let is_done = end == total;
        let delivered = send_update(SearchUpdate {
            gen,
            scanned: end as i64,
            total: total as i64,
            done: is_done,
            matches: batch,
        });
        if !delivered {
            guard.aborted = true;
            return false;
        }

        cursor = end;
        if cursor < total {
            thread::yield_now();
            if chunk_delay_ms > 0 {
                thread::sleep(Duration::from_millis(chunk_delay_ms));
            }
        }
    }

    guard.completed = true;
    true
}

// ---------------------------------------------------------------------------
// Unified AppController & Event Loop (exact port of `event_loop.zil`)
// ---------------------------------------------------------------------------

enum UiEvent {
    CharInput(u8),
    Backspace,
    QuerySet(String, u64),
    ScrollBy(i64),
    ClickAt(i64, i64),
    Resize(i64, i64),
    SearchBatch(SearchUpdate),
    CloseWindow,
}

enum LoopMsg {
    Ui(UiEvent),
    Search(SearchUpdate),
}

struct SelectionLog {
    clicks: Cell<i64>,
    last_match_pos: Cell<i64>,
    last_item_id: Cell<i64>,
    last_checksum: Cell<i64>,
}

impl SelectionLog {
    fn new() -> Self {
        Self {
            clicks: Cell::new(0),
            last_match_pos: Cell::new(-1),
            last_item_id: Cell::new(-1),
            last_checksum: Cell::new(0),
        }
    }
}

struct DispatchOutcome {
    event_kind: i32,
    #[allow(dead_code)]
    needs_repaint: bool,
    start_search: bool,
    search_gen: u64,
    search_delay_ms: u64,
    should_close: bool,
    sync_stats: SyncStats,
    hit_match_pos: i64,
    hit_item_id: i64,
}

impl DispatchOutcome {
    fn empty(query_gen: u64) -> Self {
        Self {
            event_kind: 0,
            needs_repaint: false,
            start_search: false,
            search_gen: query_gen,
            search_delay_ms: 0,
            should_close: false,
            sync_stats: SyncStats::empty(),
            hit_match_pos: -1,
            hit_item_id: -1,
        }
    }
}

struct RenderSnapshot {
    query: String,
    status_text: String,
    #[allow(dead_code)]
    footer_text: String,
    #[allow(dead_code)]
    title_text: String,
    visible_rows: Vec<VisibleRowDisplay>,
}

fn format_status_text(searching: bool, match_count: i64) -> String {
    if searching {
        "Searching...".to_string()
    } else {
        format!("{match_count} matches")
    }
}

fn format_footer_text(rows_alive: i64, selected_item_id: i64, query_gen: u64) -> String {
    if selected_item_id >= 0 {
        format!("rows={rows_alive} | selected=item_{selected_item_id} | gen={query_gen}")
    } else {
        format!("rows={rows_alive} | selected=none | gen={query_gen}")
    }
}

fn format_title_text(query: &str, searching: bool, match_count: i64) -> String {
    if query.is_empty() {
        format!("Rust Virtual List - All {match_count} Items")
    } else if searching {
        format!("Rust Virtual List - \"{query}\" (Searching...)")
    } else {
        format!("Rust Virtual List - \"{query}\" ({match_count} matches)")
    }
}

struct ActiveSearchHandle {
    cancel_flag: Arc<AtomicBool>,
    handle: JoinHandle<bool>,
}

struct AppController<'c> {
    width: i64,
    height: i64,
    scroll_y: i64,
    query: String,
    query_gen: u64,
    searching: bool,
    closing: bool,
    selected_match_pos: i64,
    selected_item_id: i64,
    stale_discarded: i64,
    stale_ok: bool,
    matches: Vec<i64>,
    frame: FrameLayout,
    viewport: Viewport<'c>,
}

impl<'c> AppController<'c> {
    fn new(items: &[CatalogItem], width: i64, height: i64) -> Self {
        let query = String::new();
        let matches = filter_all_sync(items, &query);
        let frame = compute_or_fallback(width, height, 0, matches.len() as i64);
        Self {
            width: frame.window.width,
            height: frame.window.height,
            scroll_y: frame.clamped_scroll_y,
            query,
            query_gen: 0,
            searching: false,
            closing: false,
            selected_match_pos: -1,
            selected_item_id: -1,
            stale_discarded: 0,
            stale_ok: true,
            matches,
            frame,
            viewport: Viewport::new(),
        }
    }

    fn init_viewport(&mut self, counters: &'c RowCounters) {
        let _ = self.sync_viewport(counters);
    }

    fn live_rows(&self) -> i64 {
        self.viewport.live_rows()
    }

    fn match_count(&self) -> i64 {
        self.matches.len() as i64
    }

    fn sync_viewport(&mut self, counters: &'c RowCounters) -> SyncStats {
        let first = self.frame.first_visible;
        let last = self.frame.last_visible;
        let sel = self.selected_match_pos;
        let start_u = first.max(0) as usize;
        let end_u = (last.max(first) as usize).min(self.matches.len());
        let window = if start_u < end_u {
            &self.matches[start_u..end_u]
        } else {
            &[]
        };
        let stats = self.viewport.sync(window, first, sel, counters);
        if !stats.stale_check_passed {
            self.stale_ok = false;
        }
        stats
    }

    fn begin_new_search(&mut self, counters: &'c RowCounters, delay_ms: u64) -> DispatchOutcome {
        self.query_gen += 1;
        self.matches.clear();
        self.scroll_y = 0;
        self.selected_match_pos = -1;
        self.selected_item_id = -1;
        self.searching = true;
        self.frame = compute_or_fallback(self.width, self.height, self.scroll_y, 0);
        let stats = self.sync_viewport(counters);
        DispatchOutcome {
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

    fn apply_search_update(
        &mut self,
        upd: SearchUpdate,
        counters: &'c RowCounters,
    ) -> SyncStats {
        if upd.gen != self.query_gen {
            self.stale_discarded += 1;
        } else {
            self.matches.extend_from_slice(&upd.matches);
            if upd.done {
                self.searching = false;
            }
        }
        self.frame = compute_or_fallback(
            self.width,
            self.height,
            self.scroll_y,
            self.matches.len() as i64,
        );
        self.scroll_y = self.frame.clamped_scroll_y;
        self.sync_viewport(counters)
    }

    fn dispatch(
        &mut self,
        ev: UiEvent,
        counters: &'c RowCounters,
        default_delay_ms: u64,
    ) -> DispatchOutcome {
        match ev {
            UiEvent::CharInput(ch) => {
                if !(32..=126).contains(&ch) || self.query.len() >= 128 {
                    return DispatchOutcome::empty(self.query_gen);
                }
                self.query.push(ch as char);
                self.begin_new_search(counters, default_delay_ms)
            }
            UiEvent::Backspace => {
                if self.query.pop().is_none() {
                    return DispatchOutcome::empty(self.query_gen);
                }
                self.begin_new_search(counters, default_delay_ms)
            }
            UiEvent::QuerySet(next_q, delay_ms) => {
                self.query = next_q;
                self.begin_new_search(counters, delay_ms)
            }
            UiEvent::ScrollBy(delta) => {
                self.scroll_y += delta;
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len() as i64,
                );
                self.scroll_y = self.frame.clamped_scroll_y;
                let stats = self.sync_viewport(counters);
                DispatchOutcome {
                    event_kind: 1,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                }
            }
            UiEvent::Resize(new_w, new_h) => {
                self.width = new_w;
                self.height = new_h;
                self.frame = compute_or_fallback(
                    self.width,
                    self.height,
                    self.scroll_y,
                    self.matches.len() as i64,
                );
                self.scroll_y = self.frame.clamped_scroll_y;
                let stats = self.sync_viewport(counters);
                DispatchOutcome {
                    event_kind: 2,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                }
            }
            UiEvent::ClickAt(cx, cy) => {
                let layout_pos = hit_test_row(&self.frame, cx, cy);
                let (hit_pos, hit_item) = self.viewport.hit_test_visible_rows(&self.frame, cx, cy);
                if layout_pos >= 0 && hit_pos == layout_pos {
                    self.selected_match_pos = hit_pos;
                    self.selected_item_id = hit_item;
                    let stats = self.sync_viewport(counters);
                    return DispatchOutcome {
                        event_kind: 3,
                        needs_repaint: true,
                        start_search: false,
                        search_gen: self.query_gen,
                        search_delay_ms: 0,
                        should_close: false,
                        sync_stats: stats,
                        hit_match_pos: hit_pos,
                        hit_item_id: hit_item,
                    };
                }
                let mut miss = DispatchOutcome::empty(self.query_gen);
                miss.event_kind = 3;
                miss
            }
            UiEvent::SearchBatch(upd) => {
                let stats = self.apply_search_update(upd, counters);
                DispatchOutcome {
                    event_kind: 0,
                    needs_repaint: true,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0,
                    should_close: false,
                    sync_stats: stats,
                    hit_match_pos: -1,
                    hit_item_id: -1,
                }
            }
            UiEvent::CloseWindow => {
                self.closing = true;
                DispatchOutcome {
                    event_kind: 0,
                    needs_repaint: false,
                    start_search: false,
                    search_gen: self.query_gen,
                    search_delay_ms: 0,
                    should_close: true,
                    sync_stats: SyncStats::empty(),
                    hit_match_pos: -1,
                    hit_item_id: -1,
                }
            }
        }
    }

    fn chrome_summary(&self) -> ChromeSummary {
        ChromeSummary {
            query_len: self.query.len() as i64,
            match_count: self.matches.len() as i64,
            searching: self.searching,
            query_gen: self.query_gen,
            rows_alive: self.viewport.live_rows(),
            selected_item_id: self.selected_item_id,
            frame: self.frame,
        }
    }

    fn render_rows_pass(&self) -> i64 {
        self.viewport.render_rows(&self.frame)
    }

    fn render_snapshot(&self, items: &[CatalogItem]) -> RenderSnapshot {
        let rows = self.viewport.snapshot_visible_rows(items, &self.frame);
        let alive = self.viewport.live_rows();
        let count = self.matches.len() as i64;
        RenderSnapshot {
            query: self.query.clone(),
            status_text: format_status_text(self.searching, count),
            footer_text: format_footer_text(alive, self.selected_item_id, self.query_gen),
            title_text: format_title_text(&self.query, self.searching, count),
            visible_rows: rows,
        }
    }
}

// ---------------------------------------------------------------------------
// Scripted End-to-End Correctness Scenario (exact port of `event_loop.zil` + `main.zil`)
// ---------------------------------------------------------------------------

#[derive(Default)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerMode {
    Spawn,
    Persistent,
}

struct PersistentSearchReq {
    gen: u64,
    query: String,
    delay_ms: u64,
    cancel_flag: Arc<AtomicBool>,
}

fn run_scripted_scenario(worker_mode: WorkerMode) -> ScenarioReport {
    let items = Arc::new(build_catalog(DATASET_SIZE));
    let metrics = Arc::new(SearchMetrics::new());
    let mut report = ScenarioReport {
        final_search_first_id: -1,
        final_search_second_id: -1,
        final_search_last_id: -1,
        clicked_match_pos: -1,
        clicked_item_id: -1,
        stale_key_checks_ok: true,
        ..ScenarioReport::default()
    };

    let counters = RowCounters::new();
    {
        let mut ctrl = AppController::new(&items, 800, 560);
        ctrl.init_viewport(&counters);

        let mut chrome: Vec<Box<dyn Widget>> = vec![
            Box::new(SearchBarWidget {
                query_len: 0,
                match_count: ctrl.match_count(),
                searching: false,
                query_gen: 0,
            }),
            Box::new(StatusBarWidget {
                rows_alive: ctrl.live_rows(),
                total_matches: ctrl.match_count(),
                selected_item: -1,
                query_gen: 0,
            }),
        ];

        let sel_log = SelectionLog::new();
        let row_score_fn: Box<dyn Fn(i64, i64) -> i64> =
            Box::new(|pos: i64, item_id: i64| pos * 1000 + item_id);
        let on_row_select: Box<dyn Fn(i64, i64) -> i64 + '_> =
            Box::new(|pos: i64, item_id: i64| {
                let score = row_score_fn(pos, item_id);
                sel_log.clicks.set(sel_log.clicks.get() + 1);
                sel_log.last_match_pos.set(pos);
                sel_log.last_item_id.set(item_id);
                sel_log.last_checksum.set(score);
                score
            });

        let init_checksum =
            sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass();
        let hit_sb = chrome[0].hit_test(ctrl.frame.search_bar, 20, 12);
        let miss_ft = !chrome[1].hit_test(ctrl.frame.footer_bar, 20, 12);
        let hit_ft = chrome[1].hit_test(ctrl.frame.footer_bar, 20, ctrl.frame.footer_bar.y + 8);
        report.initial_matches = ctrl.match_count();
        report.initial_live_rows = ctrl.live_rows();
        report.initial_thumb_y = ctrl.frame.scrollbar_thumb.y;
        report.chrome_render_nonzero = init_checksum != 0;
        report.chrome_hit_test_ok = hit_sb && miss_ft && hit_ft;

        let (loop_tx, loop_rx) = mpsc::channel::<LoopMsg>();
        let active_gen = Arc::new(AtomicU64::new(0));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let stage_ready = Arc::new(AtomicI32::new(0));

        let persistent_worker = if worker_mode == WorkerMode::Persistent {
            let (req_tx, req_rx) = mpsc::channel::<PersistentSearchReq>();
            let w_items = Arc::clone(&items);
            let w_active_gen = Arc::clone(&active_gen);
            let w_shutdown = Arc::clone(&shutdown_flag);
            let w_metrics = Arc::clone(&metrics);
            let w_tx = loop_tx.clone();
            let handle = thread::spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let tx = w_tx.clone();
                    let _ = run_chunked_search(
                        req.gen,
                        req.query,
                        Arc::clone(&w_items),
                        Arc::clone(&w_active_gen),
                        Arc::clone(&w_shutdown),
                        req.cancel_flag,
                        Arc::clone(&w_metrics),
                        SEARCH_CHUNK_SIZE,
                        req.delay_ms,
                        move |u| tx.send(LoopMsg::Search(u)).is_ok(),
                    );
                }
            });
            Some((req_tx, handle))
        } else {
            None
        };

        let driver_tx = loop_tx.clone();
        let driver_stage = Arc::clone(&stage_ready);
        let driver_handle = thread::spawn(move || {
            let wait_stage = |target: i32| {
                while driver_stage.load(Ordering::Acquire) < target {
                    thread::yield_now();
                }
            };

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::ScrollBy(5000)));
            wait_stage(1);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::ScrollBy(150)));
            wait_stage(2);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::Resize(960, 620)));
            wait_stage(3);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::CharInput(b'4')));
            wait_stage(4);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::CharInput(b'2')));
            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::SearchBatch(SearchUpdate {
                gen: 1,
                scanned: 500,
                total: DATASET_SIZE,
                done: false,
                matches: vec![9999],
            })));
            wait_stage(5);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::Backspace));
            wait_stage(6);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::CharInput(b'2')));
            wait_stage(7);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::ClickAt(120, 93)));
            wait_stage(8);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::QuerySet("9".to_string(), 10)));
            wait_stage(9);

            let _ = driver_tx.send(LoopMsg::Ui(UiEvent::CloseWindow));
        });

        let mut spawned_searches: Vec<ActiveSearchHandle> = Vec::new();
        let mut persistent_cancels: Vec<Arc<AtomicBool>> = Vec::new();
        let mut scroll_step: i32 = 0;
        let mut seen_gen1_chunk = false;
        let mut seen_gen5_chunk = false;

        while let Ok(msg) = loop_rx.recv() {
            let mut should_close = false;
            match msg {
                LoopMsg::Search(upd) => {
                    if upd.gen == 1 && !seen_gen1_chunk {
                        seen_gen1_chunk = true;
                        stage_ready.store(4, Ordering::Release);
                    }
                    if upd.gen == 5 && !seen_gen5_chunk {
                        seen_gen5_chunk = true;
                        stage_ready.store(9, Ordering::Release);
                    }
                    let _ = ctrl.apply_search_update(upd, &counters);
                    let _ =
                        sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass();

                    if ctrl.query_gen == 2 && !ctrl.searching {
                        report.superseded_search_matches = ctrl.match_count();
                        stage_ready.store(5, Ordering::Release);
                    } else if ctrl.query_gen == 3 && !ctrl.searching {
                        report.backspace_query_ok = ctrl.query == "4";
                        report.backspace_search_matches = ctrl.match_count();
                        stage_ready.store(6, Ordering::Release);
                    } else if ctrl.query_gen == 4 && !ctrl.searching {
                        report.final_search_query_ok = ctrl.query == "42";
                        report.final_search_matches = ctrl.match_count();
                        if ctrl.matches.len() >= 2 {
                            report.final_search_first_id = ctrl.matches[0];
                            report.final_search_second_id = ctrl.matches[1];
                            report.final_search_last_id = *ctrl.matches.last().unwrap();
                        }
                        report.final_search_live_rows = ctrl.live_rows();
                        let snap = ctrl.render_snapshot(&items);
                        report.snapshot_ok = snap.visible_rows.len() as i64 == ctrl.live_rows()
                            && snap.visible_rows.len() >= 2
                            && snap.visible_rows[0].label == "item_42 [io]"
                            && snap.visible_rows[1].label == "item_420 [ui]"
                            && snap.status_text == "111 matches"
                            && snap.query == "42";
                        stage_ready.store(7, Ordering::Release);
                    }
                }
                LoopMsg::Ui(ev) => {
                    let char_delay = if ctrl.query_gen == 0 { 2 } else { 0 };
                    let outcome = ctrl.dispatch(ev, &counters, char_delay);
                    if outcome.hit_match_pos >= 0 {
                        let _ = on_row_select(outcome.hit_match_pos, outcome.hit_item_id);
                    }
                    let _ =
                        sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass();

                    if outcome.start_search {
                        active_gen.store(outcome.search_gen, Ordering::Release);
                        let cancel_flag = Arc::new(AtomicBool::new(false));
                        let spawn_gen = outcome.search_gen;
                        let spawn_q = ctrl.query.clone();
                        let spawn_delay = outcome.search_delay_ms;

                        if let Some((ref req_tx, _)) = persistent_worker {
                            if let Some(prev) = persistent_cancels.last() {
                                prev.store(true, Ordering::Release);
                            }
                            persistent_cancels.push(Arc::clone(&cancel_flag));
                            let _ = req_tx.send(PersistentSearchReq {
                                gen: spawn_gen,
                                query: spawn_q,
                                delay_ms: spawn_delay,
                                cancel_flag,
                            });
                        } else {
                            if let Some(prev) = spawned_searches.last() {
                                prev.cancel_flag.store(true, Ordering::Release);
                            }
                            let s_items = Arc::clone(&items);
                            let s_active_gen = Arc::clone(&active_gen);
                            let s_shutdown = Arc::clone(&shutdown_flag);
                            let s_cancel = Arc::clone(&cancel_flag);
                            let s_metrics = Arc::clone(&metrics);
                            let s_tx = loop_tx.clone();
                            let handle = thread::spawn(move || {
                                run_chunked_search(
                                    spawn_gen,
                                    spawn_q,
                                    s_items,
                                    s_active_gen,
                                    s_shutdown,
                                    s_cancel,
                                    s_metrics,
                                    SEARCH_CHUNK_SIZE,
                                    spawn_delay,
                                    move |u| s_tx.send(LoopMsg::Search(u)).is_ok(),
                                )
                            });
                            spawned_searches.push(ActiveSearchHandle {
                                cancel_flag,
                                handle,
                            });
                        }
                    }

                    if outcome.event_kind == 1 {
                        scroll_step += 1;
                        if scroll_step == 1 {
                            report.after_scroll_first_visible = ctrl.frame.first_visible;
                            report.after_scroll_live_rows = ctrl.live_rows();
                            report.after_scroll_destroyed = counters.destroyed_count();
                            report.after_scroll_thumb_y = ctrl.frame.scrollbar_thumb.y;
                            stage_ready.store(1, Ordering::Release);
                        } else if scroll_step == 2 {
                            report.after_small_scroll_reused = outcome.sync_stats.reused;
                            report.after_small_scroll_created = outcome.sync_stats.created;
                            report.after_small_scroll_removed = outcome.sync_stats.removed;
                            stage_ready.store(2, Ordering::Release);
                        }
                    } else if outcome.event_kind == 2 {
                        report.after_resize_live_rows = ctrl.live_rows();
                        stage_ready.store(3, Ordering::Release);
                    } else if outcome.event_kind == 3 {
                        stage_ready.store(8, Ordering::Release);
                    }

                    if outcome.should_close {
                        should_close = true;
                    }
                }
            }

            if should_close {
                shutdown_flag.store(true, Ordering::Release);
                for h in &spawned_searches {
                    h.cancel_flag.store(true, Ordering::Release);
                }
                for flag in &persistent_cancels {
                    flag.store(true, Ordering::Release);
                }
                break;
            }
        }

        drop(loop_rx);
        drop(loop_tx);
        if let Some((req_tx, handle)) = persistent_worker {
            drop(req_tx);
            let _ = handle.join();
        }
        for task in spawned_searches {
            let _ = task.handle.join();
        }
        let _ = driver_handle.join();

        report.stale_batches_discarded = ctrl.stale_discarded;
        report.clicked_match_pos = sel_log.last_match_pos.get();
        report.clicked_item_id = sel_log.last_item_id.get();
        report.click_callback_count = sel_log.clicks.get();
        report.stale_key_checks_ok = ctrl.stale_ok;
    }

    report.rows_created = counters.created_count();
    report.rows_destroyed = counters.destroyed_count();
    report.tasks_started = metrics.started();
    report.tasks_finished = metrics.finished();
    report.tasks_cancelled = metrics.cancelled();
    report
}

fn verify_smoke_report(r: &ScenarioReport) -> i32 {
    if r.initial_matches != 10_000 {
        return 11;
    }
    if r.initial_live_rows != 16 {
        return 12;
    }
    if !r.chrome_render_nonzero {
        return 13;
    }
    if !r.chrome_hit_test_ok {
        return 14;
    }
    if r.after_scroll_first_visible != 166 {
        return 21;
    }
    if r.after_scroll_live_rows < 16 || r.after_scroll_live_rows > 20 {
        return 22;
    }
    if r.after_scroll_destroyed < 16 {
        return 23;
    }
    if r.after_scroll_thumb_y <= r.initial_thumb_y {
        return 27;
    }
    if r.after_small_scroll_removed != 5 {
        return 24;
    }
    if r.after_small_scroll_created != 5 {
        return 25;
    }
    if r.after_small_scroll_reused < 11 {
        return 26;
    }
    if r.after_resize_live_rows <= 16 || r.after_resize_live_rows > 22 {
        return 31;
    }
    if r.superseded_search_matches != 111 {
        return 40;
    }
    if !r.backspace_query_ok {
        return 47;
    }
    if r.backspace_search_matches != 1111 {
        return 48;
    }
    if !r.final_search_query_ok {
        return 49;
    }
    if r.final_search_matches != 111 {
        return 41;
    }
    if r.final_search_first_id != 42 {
        return 42;
    }
    if r.final_search_second_id != 420 {
        return 43;
    }
    if r.final_search_last_id != 4299 {
        return 44;
    }
    if r.final_search_live_rows < 16 || r.final_search_live_rows > 22 {
        return 45;
    }
    if r.stale_batches_discarded < 1 {
        return 46;
    }
    if !r.snapshot_ok {
        return 50;
    }
    if r.click_callback_count != 1 {
        return 51;
    }
    if r.clicked_match_pos != 1 {
        return 52;
    }
    if r.clicked_item_id != 420 {
        return 53;
    }
    if !r.stale_key_checks_ok {
        return 61;
    }
    if r.rows_created < 40 {
        return 62;
    }
    if r.rows_created != r.rows_destroyed {
        return 63;
    }
    if r.tasks_started != 5 {
        return 64;
    }
    if r.tasks_started != r.tasks_finished {
        return 65;
    }
    if r.tasks_cancelled < 2 {
        return 66;
    }
    0
}

// ---------------------------------------------------------------------------
// Repeatable Micro-Latency & Async Search Throughput Benchmark (--bench N)
// ---------------------------------------------------------------------------

fn read_peak_rss_kb() -> i64 {
    if let Ok(status) = fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmHWM:") {
                if let Some(num_str) = rest.split_whitespace().next() {
                    if let Ok(kb) = num_str.parse::<i64>() {
                        return kb;
                    }
                }
            }
        }
    }
    0
}

fn percentile_u64(sorted: &[u64], pct: usize) -> u64 {
    let n = sorted.len();
    if n == 0 {
        return 0;
    }
    let idx = ((n - 1) * pct) / 100;
    sorted[idx]
}

fn run_benchmark(rounds: usize, worker_mode: WorkerMode) -> i32 {
    let total_start = Instant::now();
    let items = Arc::new(build_catalog(DATASET_SIZE));
    let metrics = Arc::new(SearchMetrics::new());
    let counters = RowCounters::new();

    let mut checksum: i64 = 0;
    let mut scroll_ops: i64 = 0;
    let scroll_ns: u64;
    let search_ns: u64;
    let input_to_paint_p50_ns: u64;
    let input_to_paint_p95_ns: u64;
    let stale_ok: bool;

    {
        let mut ctrl = AppController::new(&items, 800, 560);
        ctrl.init_viewport(&counters);

        let mut chrome: Vec<Box<dyn Widget>> = vec![
            Box::new(SearchBarWidget {
                query_len: 0,
                match_count: ctrl.match_count(),
                searching: false,
                query_gen: 0,
            }),
            Box::new(StatusBarWidget {
                rows_alive: ctrl.live_rows(),
                total_matches: ctrl.match_count(),
                selected_item: -1,
                query_gen: 0,
            }),
        ];

        let sel_log = SelectionLog::new();
        let on_row_select: Box<dyn Fn(i64, i64) -> i64 + '_> =
            Box::new(|pos: i64, item_id: i64| {
                let score = pos * 1000 + item_id;
                sel_log.clicks.set(sel_log.clicks.get() + 1);
                sel_log.last_match_pos.set(pos);
                sel_log.last_item_id.set(item_id);
                sel_log.last_checksum.set(score);
                score
            });

        // Phase A: Scroll + Resize + Viewport Sync + Render + Hit-Test (20 ops/round)
        let scroll_deltas = [5000, 150, 150, -300, 90_000, -45_000, 120, -50_120];
        let resizes = [(960, 620), (640, 400), (1280, 720), (800, 560)];
        let click_ys = [93, 123, 153, 183, 213, 243, 273, 303];

        let mut event_latencies_ns: Vec<u64> = Vec::with_capacity(rounds * 20);

        let t_scroll_start = Instant::now();
        for _ in 0..rounds {
            for &delta in &scroll_deltas {
                let ev_t0 = Instant::now();
                let _ = ctrl.dispatch(UiEvent::ScrollBy(delta), &counters, 0);
                checksum = checksum.wrapping_add(
                    sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass(),
                );
                event_latencies_ns.push(ev_t0.elapsed().as_nanos() as u64);
                scroll_ops += 1;
            }
            for &(w, h) in &resizes {
                let ev_t0 = Instant::now();
                let _ = ctrl.dispatch(UiEvent::Resize(w, h), &counters, 0);
                checksum = checksum.wrapping_add(
                    sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass(),
                );
                event_latencies_ns.push(ev_t0.elapsed().as_nanos() as u64);
                scroll_ops += 1;
            }
            for &cy in &click_ys {
                let ev_t0 = Instant::now();
                let outcome = ctrl.dispatch(UiEvent::ClickAt(120, cy), &counters, 0);
                if outcome.hit_match_pos >= 0 {
                    checksum = checksum
                        .wrapping_add(on_row_select(outcome.hit_match_pos, outcome.hit_item_id));
                }
                checksum = checksum.wrapping_add(
                    sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass(),
                );
                event_latencies_ns.push(ev_t0.elapsed().as_nanos() as u64);
                scroll_ops += 1;
            }
        }
        scroll_ns = t_scroll_start.elapsed().as_nanos() as u64;
        event_latencies_ns.sort_unstable();
        input_to_paint_p50_ns = percentile_u64(&event_latencies_ns, 50);
        input_to_paint_p95_ns = percentile_u64(&event_latencies_ns, 95);

        // Phase B: Full 10,000-item chunked async search (no artificial sleep)
        let active_gen = Arc::new(AtomicU64::new(0));
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let queries = [("42", 111i64), ("4", 1111i64), ("[io]", 2500i64), ("77", 111i64)];

        if worker_mode == WorkerMode::Persistent {
            let (req_tx, req_rx) = mpsc::channel::<PersistentSearchReq>();
            let (reply_tx, reply_rx) = mpsc::channel::<SearchUpdate>();
            let w_items = Arc::clone(&items);
            let w_active_gen = Arc::clone(&active_gen);
            let w_shutdown = Arc::clone(&shutdown_flag);
            let w_metrics = Arc::clone(&metrics);
            let worker_handle = thread::spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    let tx = reply_tx.clone();
                    let _ = run_chunked_search(
                        req.gen,
                        req.query,
                        Arc::clone(&w_items),
                        Arc::clone(&w_active_gen),
                        Arc::clone(&w_shutdown),
                        req.cancel_flag,
                        Arc::clone(&w_metrics),
                        SEARCH_CHUNK_SIZE,
                        req.delay_ms,
                        move |u| tx.send(u).is_ok(),
                    );
                }
            });

            let t_search_start = Instant::now();
            for r in 0..rounds {
                let (q, expected_matches) = queries[r % queries.len()];
                let outcome = ctrl.dispatch(UiEvent::QuerySet(q.to_string(), 0), &counters, 0);
                active_gen.store(outcome.search_gen, Ordering::Release);

                let cancel_flag = Arc::new(AtomicBool::new(false));
                let _ = req_tx.send(PersistentSearchReq {
                    gen: outcome.search_gen,
                    query: ctrl.query.clone(),
                    delay_ms: 0,
                    cancel_flag,
                });

                while let Ok(upd) = reply_rx.recv() {
                    let done = upd.done;
                    let _ = ctrl.apply_search_update(upd, &counters);
                    if done {
                        break;
                    }
                }

                if ctrl.match_count() != expected_matches {
                    eprintln!(
                        "search mismatch on query={q}: got {}, expected {expected_matches}",
                        ctrl.match_count()
                    );
                    drop(req_tx);
                    let _ = worker_handle.join();
                    return 71;
                }
                checksum = checksum.wrapping_add(
                    sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass(),
                );
            }
            search_ns = t_search_start.elapsed().as_nanos() as u64;
            drop(req_tx);
            let _ = worker_handle.join();
        } else {
            let t_search_start = Instant::now();
            for r in 0..rounds {
                let (q, expected_matches) = queries[r % queries.len()];
                let outcome = ctrl.dispatch(UiEvent::QuerySet(q.to_string(), 0), &counters, 0);
                active_gen.store(outcome.search_gen, Ordering::Release);

                let (tx, rx) = mpsc::channel::<SearchUpdate>();
                let cancel_flag = Arc::new(AtomicBool::new(false));
                let s_items = Arc::clone(&items);
                let s_active_gen = Arc::clone(&active_gen);
                let s_shutdown = Arc::clone(&shutdown_flag);
                let s_cancel = Arc::clone(&cancel_flag);
                let s_metrics = Arc::clone(&metrics);
                let spawn_gen = outcome.search_gen;
                let spawn_q = ctrl.query.clone();

                let handle = thread::spawn(move || {
                    run_chunked_search(
                        spawn_gen,
                        spawn_q,
                        s_items,
                        s_active_gen,
                        s_shutdown,
                        s_cancel,
                        s_metrics,
                        SEARCH_CHUNK_SIZE,
                        0,
                        move |u| tx.send(u).is_ok(),
                    )
                });

                while let Ok(upd) = rx.recv() {
                    let done = upd.done;
                    let _ = ctrl.apply_search_update(upd, &counters);
                    if done {
                        break;
                    }
                }
                let _ = handle.join();

                if ctrl.match_count() != expected_matches {
                    eprintln!(
                        "search mismatch on query={q}: got {}, expected {expected_matches}",
                        ctrl.match_count()
                    );
                    return 71;
                }
                checksum = checksum.wrapping_add(
                    sync_chrome(&ctrl.chrome_summary(), &mut chrome) + ctrl.render_rows_pass(),
                );
            }
            search_ns = t_search_start.elapsed().as_nanos() as u64;
        }
        stale_ok = ctrl.stale_ok;
    }

    let elapsed_us = total_start.elapsed().as_micros() as u64;
    let rows_created = counters.created_count();
    let rows_destroyed = counters.destroyed_count();
    let tasks_started = metrics.started();
    let tasks_finished = metrics.finished();
    let tasks_cancelled = metrics.cancelled();
    let peak_rss_kb = read_peak_rss_kb();

    if !stale_ok {
        return 72;
    }
    if rows_created != rows_destroyed {
        return 73;
    }
    if tasks_started != rounds as i64 || tasks_started != tasks_finished {
        return 74;
    }

    let scroll_sync_ns_per_op = if scroll_ops > 0 {
        scroll_ns / (scroll_ops as u64)
    } else {
        0
    };
    let search_10k_us = if rounds > 0 {
        (search_ns / 1000) / (rounds as u64)
    } else {
        0
    };

    let worker_mode_str = match worker_mode {
        WorkerMode::Spawn => "spawn",
        WorkerMode::Persistent => "persistent",
    };

    println!("mode=bench");
    println!("worker_mode={worker_mode_str}");
    println!("status=ok");
    println!("rounds={rounds}");
    println!("ops={scroll_ops}");
    println!("scroll_ops={scroll_ops}");
    println!("elapsed_us={elapsed_us}");
    println!("scroll_sync_ns_per_op={scroll_sync_ns_per_op}");
    println!("input_to_paint_p50_ns={input_to_paint_p50_ns}");
    println!("input_to_paint_p95_ns={input_to_paint_p95_ns}");
    println!("search_10k_us={search_10k_us}");
    println!("peak_rss_kb={peak_rss_kb}");
    println!("rows_created={rows_created}");
    println!("rows_destroyed={rows_destroyed}");
    println!("tasks_started={tasks_started}");
    println!("tasks_finished={tasks_finished}");
    println!("tasks_cancelled={tasks_cancelled}");
    println!("checksum={checksum}");
    0
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut is_bench = false;
    let mut rounds: usize = 50;
    let mut worker_mode = WorkerMode::Spawn;

    let mut i = 1usize;
    while i < args.len() {
        match args[i].as_str() {
            "--bench" => {
                is_bench = true;
                if i + 1 < args.len() && !args[i + 1].starts_with("--") {
                    if let Ok(parsed) = args[i + 1].parse::<usize>() {
                        rounds = parsed;
                        i += 1;
                    }
                }
            }
            "--smoke" => {
                is_bench = false;
            }
            "--worker-mode" => {
                if i + 1 >= args.len() {
                    eprintln!("--worker-mode requires 'spawn' or 'persistent'");
                    process::exit(2);
                }
                i += 1;
                worker_mode = match args[i].as_str() {
                    "spawn" => WorkerMode::Spawn,
                    "persistent" => WorkerMode::Persistent,
                    other => {
                        eprintln!("unknown --worker-mode '{other}' (expected 'spawn' or 'persistent')");
                        process::exit(2);
                    }
                };
            }
            other => {
                eprintln!("unknown argument '{other}'");
                process::exit(2);
            }
        }
        i += 1;
    }

    if is_bench {
        let code = run_benchmark(rounds.max(1), worker_mode);
        if code != 0 {
            process::exit(code);
        }
        return;
    }

    let start = Instant::now();
    let report = run_scripted_scenario(worker_mode);
    let elapsed_us = start.elapsed().as_micros() as u64;
    let code = verify_smoke_report(&report);
    if code != 0 {
        eprintln!("smoke assertion failed with code {code}");
        process::exit(code);
    }
    let peak_rss_kb = read_peak_rss_kb();
    let worker_mode_str = match worker_mode {
        WorkerMode::Spawn => "spawn",
        WorkerMode::Persistent => "persistent",
    };
    println!("mode=smoke");
    println!("worker_mode={worker_mode_str}");
    println!("status=ok");
    println!("elapsed_us={elapsed_us}");
    println!("peak_rss_kb={peak_rss_kb}");
    println!("rows_created={}", report.rows_created);
    println!("rows_destroyed={}", report.rows_destroyed);
    println!("tasks_started={}", report.tasks_started);
    println!("tasks_finished={}", report.tasks_finished);
    println!("tasks_cancelled={}", report.tasks_cancelled);
    println!("stale_batches_discarded={}", report.stale_batches_discarded);
}
