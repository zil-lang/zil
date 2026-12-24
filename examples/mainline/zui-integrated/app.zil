// Shared ZUI integrated application controller (`IntegratedApp<@w>`)
// unifying standard ZUI widgets (`std.ui_widget`, `std.ui_layout`, `std.ui_raster`,
// `std.ui_input`), cooperative `serial @w {}` concurrency, chunked 10,000-item
// background search, real row-data binding (`ListViewWidget.bind_rows`),
// full software RGBA rasterization, Z-order/clip verification, canonical
// `client_to_logical` scaling, and `std.time.monotonic_ns` latency measurement.
//
// Latency measurement tiers (kept strictly distinct across benchmarks/hosts):
// 1. Headless logical render (zui-vlist parity benchmark): virtual-window/state update only.
// 2. Headless 600x360 software RGBA rasterization (`main.zil`): widget routing + PaintList +
//    600x360 software RGBA rasterization (`headless_600x360_raster_p50_us`/`p95_us`).
// 3. Win32 coalesced input-to-EndPaint (`win32_host.zil`): first pending Win32 input timestamp
//    through UI dispatch + RGBA->BGRA + StretchDIBits + EndPaint (`coalesced_input_to_endpaint_*`).
//
// Zero `Atomic*`, zero `Cell`, zero `Mutex`, and zero `SearchUpdate` channels
// inside the UI/search domain.

import std.int;
import std.string;
import std.task;
import std.time;
import std.ui_input as input;
import std.ui_layout as layout;
import std.ui_raster as raster;
import std.ui_scene as scene;
import std.ui_widget as widget;

pub fn dataset_size() -> i64 { return 10000; }
pub fn string_byte_limit() -> i64 { return 128; }
pub fn default_width() -> i64 { return 600; }
pub fn default_height() -> i64 { return 360; }

pub fn id_search_input() -> i64 { return 1; }
pub fn id_io_filter() -> i64 { return 2; }
pub fn id_clear_button() -> i64 { return 3; }
pub fn id_list_view() -> i64 { return 4; }
pub fn id_status_badge() -> i64 { return 5; }

pub fn backdrop_color() -> raster.Color {
    return scene.Theme.dark().bg;
}

pub fn badge_idle_color() -> raster.Color {
    return scene.Theme.dark().accent;
}

pub fn badge_busy_color() -> raster.Color {
    return scene.Theme.dark().danger;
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

pub fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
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

pub fn string_eq_bytes(value: string.String^, expected: [u8]^) -> bool {
    return bytes_eq(string.as_bytes(value), expected);
}

pub fn append_i64(dst: string.String~, value: i64) {
    let dec = int.format_i64(value);
    let _ = string.append(dst, dec.bytes[0..dec.len]^, string_byte_limit());
}

// ---------------------------------------------------------------------------
// Catalog & Chunked Async Search
// ---------------------------------------------------------------------------

pub struct CatalogItem {
    pub id: i64,
    pub category: i32,
    pub label: string.String,
}

pub struct Catalog {
    pub items: Vec<CatalogItem>,
}

pub fn format_catalog_label(id: i64) -> string.String {
    let cat = i32(id % 4);
    var label = string.empty();
    let _ = string.reserve(label~, 24, string_byte_limit());
    let _ = string.append(label~, "item_", string_byte_limit());
    append_i64(label~, id);
    if cat == 0 {
        let _ = string.append(label~, " [ui]", string_byte_limit());
    } else if cat == 1 {
        let _ = string.append(label~, " [net]", string_byte_limit());
    } else if cat == 2 {
        let _ = string.append(label~, " [io]", string_byte_limit());
    } else {
        let _ = string.append(label~, " [sys]", string_byte_limit());
    }
    return label;
}

pub fn build_catalog(count: i64) -> Vec<CatalogItem> {
    var items: Vec<CatalogItem> = Vec.new();
    let _ = items.reserve(count);
    var i: i64 = 0;
    while i < count {
        let cat = i32(i % 4);
        items.push(CatalogItem {
            id: i,
            category: cat,
            label: format_catalog_label(i),
        });
        i += 1;
    }
    return items;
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

pub fn matches_predicate(item: CatalogItem^, query: string.String^, only_io: bool) -> bool {
    if only_io && item.category != 2 {
        return false;
    }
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

pub fn filter_all_sync(
    items: Vec<CatalogItem>^,
    query: string.String^,
    only_io: bool,
) -> Vec<i64> {
    var out: Vec<i64> = Vec.new();
    let total = items.len();
    if !only_io && string.is_empty(query) {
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
        if matches_predicate(item, query, only_io) {
            out.push(item.id);
        }
        i += 1;
    }
    return out;
}

pub struct SearchMetrics {
    pub tasks_started: i64,
    pub tasks_finished: i64,
    pub tasks_cancelled: i64,
}

impl SearchMetrics {
    pub fn new() -> SearchMetrics {
        return SearchMetrics {
            tasks_started: 0,
            tasks_finished: 0,
            tasks_cancelled: 0,
        };
    }
}

pub struct SearchRequest {
    pub gen: u64,
    pub query: string.String,
    pub only_io: bool,
    pub delay_ms: u64,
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

pub struct SearchChunk {
    pub ids: Vec<i64>,
    pub labels: Vec<string.String>,
}

pub fn run_chunked_search<@w, @a>(
    req: SearchRequest,
    catalog: Catalog@a,
    is_gen_active: (dyn Fn^(u64) -> bool)@w,
    on_chunk: (dyn Fn^(u64, SearchChunk, bool) -> bool)@w,
    metrics: SearchMetrics@w,
    chunk_size: i64,
) -> bool {
    let gen = req.gen;
    let query = req.query;
    let only_io = req.only_io;
    let chunk_delay_ms = req.delay_ms;
    metrics.tasks_started += 1;
    var aborted = false;
    defer {
        if aborted || is_cancelled() {
            metrics.tasks_cancelled += 1;
        }
        metrics.tasks_finished += 1;
    }

    let total = catalog.items.len();
    let step = if chunk_size > 0 { chunk_size } else { 500 };
    var cursor: i64 = 0;

    while cursor < total {
        if is_cancelled() || !is_gen_active(gen) {
            aborted = true;
            return false;
        }

        let end = if cursor + step < total { cursor + step } else { total };
        var batch_ids: Vec<i64> = Vec.new();
        var batch_labels: Vec<string.String> = Vec.new();
        var idx = cursor;
        while idx < end {
            let item = catalog.items.at(idx);
            if matches_predicate(item, query^, only_io) {
                batch_ids.push(item.id);
                batch_labels.push(clone_string(item.label^));
            }
            idx += 1;
        }

        if is_cancelled() || !is_gen_active(gen) {
            aborted = true;
            return false;
        }

        let is_done = end == total;
        let chunk = SearchChunk {
            ids: batch_ids,
            labels: batch_labels,
        };
        if !on_chunk(gen, chunk, is_done) {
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

// ---------------------------------------------------------------------------
// Latency Histogram (`std.time.monotonic_ns`)
// ---------------------------------------------------------------------------

pub struct LatencyHistogram {
    pub enabled: bool,
    pub require_w: i64,
    pub require_h: i64,
    pub samples_ns: Vec<u64>,
    pub samples_idle: i64,
    pub samples_during_search: i64,
    pub non_600x360_samples: i64,
    pub rejected_wrong_size: i64,
}

impl LatencyHistogram {
    pub fn new() -> LatencyHistogram {
        return LatencyHistogram {
            enabled: true,
            require_w: 0,
            require_h: 0,
            samples_ns: Vec.new(),
            samples_idle: 0,
            samples_during_search: 0,
            non_600x360_samples: 0,
            rejected_wrong_size: 0,
        };
    }

    pub fn disabled() -> LatencyHistogram {
        return LatencyHistogram {
            enabled: false,
            require_w: 0,
            require_h: 0,
            samples_ns: Vec.new(),
            samples_idle: 0,
            samples_during_search: 0,
            non_600x360_samples: 0,
            rejected_wrong_size: 0,
        };
    }

    pub fn set_enabled(self~, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn set_required_size(self~, width: i64, height: i64) {
        self.require_w = width;
        self.require_h = height;
    }

    pub fn record(self~, elapsed_ns: u64, during_search: bool) {
        if !self.enabled {
            return;
        }
        self.samples_ns.push(elapsed_ns);
        if during_search {
            self.samples_during_search += 1;
        } else {
            self.samples_idle += 1;
        }
    }

    pub fn record_frame(
        self~,
        elapsed_ns: u64,
        during_search: bool,
        surface_w: i64,
        surface_h: i64,
    ) {
        if !self.enabled {
            return;
        }
        if self.require_w > 0 && self.require_h > 0 && (surface_w != self.require_w || surface_h != self.require_h) {
            self.rejected_wrong_size += 1;
            return;
        }
        if surface_w != default_width() || surface_h != default_height() {
            self.non_600x360_samples += 1;
        }
        self.samples_ns.push(elapsed_ns);
        if during_search {
            self.samples_during_search += 1;
        } else {
            self.samples_idle += 1;
        }
    }

    pub fn count(self^) -> i64 {
        return self.samples_ns.len();
    }

    pub fn percentile_us(self^, pct: i64) -> i64 {
        let n = self.samples_ns.len();
        if n <= 0 {
            return 0;
        }
        var sorted: Vec<u64> = Vec.new();
        let _ = sorted.reserve(n);
        var i: i64 = 0;
        while i < n {
            sorted.push(self.samples_ns.at(i).*);
            i += 1;
        }
        var pos: i64 = 1;
        while pos < n {
            let key = sorted.at(pos).*;
            var j = pos - 1;
            while j >= 0 && sorted.at(j).* > key {
                let prev = sorted.at(j).*;
                sorted.at_mut(j + 1).* = prev;
                j -= 1;
            }
            sorted.at_mut(j + 1).* = key;
            pos += 1;
        }
        var rank = (pct * n + 99) / 100 - 1;
        if rank < 0 {
            rank = 0;
        }
        if rank >= n {
            rank = n - 1;
        }
        return i64(sorted.at(rank).* / 1000u64);
    }

    pub fn p50_us(self^) -> i64 {
        return self.percentile_us(50);
    }

    pub fn p95_us(self^) -> i64 {
        return self.percentile_us(95);
    }
}

// ---------------------------------------------------------------------------
// Overlaid Clipped Status Badge Widget (`z_order` + `clip` consistency)
// ---------------------------------------------------------------------------

pub struct StatusBadgeWidget<@w> {
    pub id: i64,
    pub label: string.String,
    pub bounds: layout.Rect,
    pub searching: bool,
    pub mounted: bool,
    pub clicks: i64,
    pub on_click: Option<(dyn Fn^() -> ())@w>,
}

impl<@w> StatusBadgeWidget<@w> {
    pub fn with_callback(
        id: i64,
        label: [u8]^,
        on_click: (dyn Fn^() -> ())@w,
    ) -> StatusBadgeWidget<@w> {
        return StatusBadgeWidget {
            id: id,
            label: make_string(label),
            bounds: layout.Rect.empty(),
            searching: false,
            mounted: false,
            clicks: 0,
            on_click: Option.Some(on_click),
        };
    }
}

impl<@w> widget.UiWidget<@w> for StatusBadgeWidget<@w> {
    fn widget_id(self^) -> i64 with sync {
        return self.id;
    }

    fn bounds(self^) -> layout.Rect with sync {
        return self.bounds;
    }

    fn is_focusable(self^) -> bool with sync {
        return false;
    }

    fn is_mounted(self^) -> bool with sync {
        return self.mounted;
    }

    fn set_focused(self~, _focused: bool) with sync {}

    fn mount(self~) -> bool with sync {
        if self.mounted {
            return false;
        }
        self.mounted = true;
        return true;
    }

    fn unmount(self~) -> bool with sync {
        if !self.mounted {
            return false;
        }
        self.mounted = false;
        return true;
    }

    fn measure(self^, available: widget.Size) -> widget.Size with sync {
        let w = if available.width > 0 && 156 > available.width { available.width } else { 156 };
        let h = if available.height > 0 && 24 > available.height { available.height } else { 24 };
        return widget.Size.new(w, h);
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds;
    }

    fn paint(self^, list: raster.PaintList~, _focused: bool) with sync {
        let theme = scene.Theme.dark();
        let bg = if self.searching { theme.danger } else { theme.accent };
        let border = theme.border;
        let fg = theme.text;
        list.fill_rect(self.bounds, bg, false);
        list.stroke_rect(self.bounds, border, 1, false);
        let inner_w = if self.bounds.width > 12 { self.bounds.width - 12 } else { 0 };
        let inner_h = if self.bounds.height > 8 { self.bounds.height - 8 } else { 0 };
        let inner = layout.Rect.new(self.bounds.x + 8, self.bounds.y + 6, inner_w, inner_h);
        list.draw_text_bytes(inner, string.as_bytes(self.label^), fg);
    }

    fn handle_event(self~, event: input.InputEvent, _focused: bool) -> widget.EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.clicks += 1;
                    return widget.EventOutcome.with_callback(true, false, self.on_click);
                }
                return widget.EventOutcome.ignored();
            }
            _ => {
                return widget.EventOutcome.ignored();
            }
        };
    }
}

// ---------------------------------------------------------------------------
// Flex Layout Geometry & Action Bridge
// ---------------------------------------------------------------------------

pub struct FrameGeometry {
    pub viewport: layout.Rect,
    pub toolbar: layout.Rect,
    pub search_box: layout.Rect,
    pub io_filter: layout.Rect,
    pub clear_button: layout.Rect,
    pub list_view: layout.Rect,
    pub badge_bounds: layout.Rect,
    pub badge_clip: layout.Rect,
}

pub fn compute_frame_geometry(width: i64, height: i64) -> FrameGeometry {
    let safe_w = if width >= 420 { width } else { 420 };
    let safe_h = if height >= 260 { height } else { 260 };
    let viewport = layout.Rect.new(0, 0, safe_w, safe_h);
    let inner = viewport.inset(layout.Insets.all(10)) match {
        .ok(r) => r,
        .err(_) => viewport,
    };

    let col_items = [
        layout.FlexItem.fixed(36),
        layout.FlexItem.flexible(120, 4096, 1, 240),
    ];
    var col_out = [layout.Rect.empty(), layout.Rect.empty()];
    let _ = layout.layout_flex(
        inner,
        layout.FlexAxis.Column,
        col_items[..]^,
        8,
        layout.Align.Start,
        layout.Align.Stretch,
        col_out[..]~,
    );
    let toolbar = col_out[0];
    let list_view = col_out[1];

    let row_items = [
        layout.FlexItem.flexible(160, 4096, 1, 240),
        layout.FlexItem.fixed(118),
        layout.FlexItem.fixed(86),
    ];
    var row_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()];
    let _ = layout.layout_flex(
        toolbar,
        layout.FlexAxis.Row,
        row_items[..]^,
        8,
        layout.Align.Start,
        layout.Align.Stretch,
        row_out[..]~,
    );

    // Overlay badge overlaps top-right of `list_view` with a custom clip cutting
    // off its rightmost 40px so both paint clipping and pointer fall-through are verified.
    let badge_w: i64 = 156;
    let badge_h: i64 = 24;
    let badge_clip_w: i64 = 116;
    var badge_x = list_view.right() - 172;
    if badge_x < list_view.x + 80 {
        badge_x = list_view.x + 80;
    }
    let badge_y = list_view.y + 6;
    let badge_bounds = layout.Rect.new(badge_x, badge_y, badge_w, badge_h);
    let badge_clip = layout.Rect.new(badge_x, badge_y, badge_clip_w, badge_h);

    return FrameGeometry {
        viewport: viewport,
        toolbar: toolbar,
        search_box: row_out[0],
        io_filter: row_out[1],
        clear_button: row_out[2],
        list_view: list_view,
        badge_bounds: badge_bounds,
        badge_clip: badge_clip,
    };
}

// Canonical integer coordinate scaling matching Win32 GDI `StretchDIBits`
// stretching logical `[0..logical_w) x [0..logical_h)` onto client
// `[0..client_w) x [0..client_h)`. Guards non-positive spans cleanly.
fn scale_coord_1d(coord: i64, src_span: i64, dst_span: i64) -> i64 {
    if src_span <= 0 || dst_span <= 0 {
        return coord;
    }
    if src_span == dst_span {
        return coord;
    }
    if coord < 0 {
        return -(((-coord) * dst_span + src_span - 1) / src_span);
    }
    let mapped = ((2 * coord + 1) * dst_span) / (2 * src_span);
    if coord < src_span && mapped >= dst_span {
        return dst_span - 1;
    }
    return mapped;
}

pub fn client_to_logical(
    client_x: i64,
    client_y: i64,
    client_w: i64,
    client_h: i64,
    logical_w: i64,
    logical_h: i64,
) -> (i64, i64) {
    if client_w <= 0 || client_h <= 0 || logical_w <= 0 || logical_h <= 0 {
        return (client_x, client_y);
    }
    return (
        scale_coord_1d(client_x, client_w, logical_w),
        scale_coord_1d(client_y, client_h, logical_h),
    );
}

pub fn logical_to_client(
    logical_x: i64,
    logical_y: i64,
    client_w: i64,
    client_h: i64,
    logical_w: i64,
    logical_h: i64,
) -> (i64, i64) {
    if client_w <= 0 || client_h <= 0 || logical_w <= 0 || logical_h <= 0 {
        return (logical_x, logical_y);
    }
    return (
        scale_coord_1d(logical_x, logical_w, client_w),
        scale_coord_1d(logical_y, logical_h, client_h),
    );
}

// Raw OS client-area pointer event paired with the client area dimensions
// active when the pointer message was queued. Converted to logical widget
// coordinates strictly inside the `serial @w {}` UI task against `ctrl`'s own
// authoritative layout/surface dimensions so queued `Resize` + immediate click
// can never race with stale frame snapshots on the OS message thread.
pub enum ClientPointerKind {
    Move,
    Down(i32),
    Up(i32),
}

pub struct ClientPointerEvent {
    pub kind: ClientPointerKind,
    pub client_x: i64,
    pub client_y: i64,
    pub client_w: i64,
    pub client_h: i64,
}

// Plain `@w`-resident callback flags mutated directly by `(dyn Fn^() -> void)@w`
// inside `serial @w {}` — zero `Cell`, zero `Mutex`, zero `Atomic*`.
pub struct ActionBridge {
    pub filter_toggled: bool,
    pub clear_requested: bool,
    pub toggle_callbacks: i64,
    pub clear_callbacks: i64,
    pub badge_callbacks: i64,
}

impl ActionBridge {
    pub fn new() -> ActionBridge {
        return ActionBridge {
            filter_toggled: false,
            clear_requested: false,
            toggle_callbacks: 0,
            clear_callbacks: 0,
            badge_callbacks: 0,
        };
    }
}

pub struct DispatchStep {
    pub handled: bool,
    pub start_search: bool,
    pub search_gen: u64,
    pub search_delay_ms: u64,
    pub executed_cmds: i64,
    pub checksum: u64,
}

fn format_badge_label(searching: bool, match_count: i64) -> string.String {
    if searching {
        return make_string("Searching...");
    }
    var s = string.empty();
    append_i64(s~, match_count);
    let _ = string.append(s~, " items", string_byte_limit());
    return s;
}

pub fn format_title_text(
    query: string.String^,
    only_io: bool,
    searching: bool,
    match_count: i64,
    selected_item_id: i64,
) -> string.String {
    var s = make_string("ZIL ZUI Integrated - ");
    if string.is_empty(query) {
        let _ = string.append(s~, "All", string_byte_limit());
    } else {
        let _ = string.append(s~, "\"", string_byte_limit());
        let _ = string.append(s~, string.as_bytes(query), string_byte_limit());
        let _ = string.append(s~, "\"", string_byte_limit());
    }
    if only_io {
        let _ = string.append(s~, " [io]", string_byte_limit());
    }
    let _ = string.append(s~, " (", string_byte_limit());
    if searching {
        let _ = string.append(s~, "Searching...", string_byte_limit());
    } else {
        append_i64(s~, match_count);
        let _ = string.append(s~, " matches", string_byte_limit());
    }
    if selected_item_id >= 0 {
        let _ = string.append(s~, ", sel #", string_byte_limit());
        append_i64(s~, selected_item_id);
    }
    let _ = string.append(s~, ")", string_byte_limit());
    return s;
}

fn make_surface(width: i64, height: i64) -> raster.Surface {
    raster.Surface.new(width, height) match {
        .ok(s) => { return s; }
        .err(_) => {
            raster.Surface.new(420, 260) match {
                .ok(fallback) => { return fallback; }
                .err(_) => { loop {} }
            };
        }
    };
}

// ---------------------------------------------------------------------------
// IntegratedApp<@w>
// ---------------------------------------------------------------------------

pub struct IntegratedApp<@w> {
    pub host: widget.WidgetHost<@w>@w,
    pub search_input: widget.TextInputWidget<@w>@w,
    pub io_filter: widget.CheckboxWidget<@w>@w,
    pub clear_button: widget.ButtonWidget<@w>@w,
    pub list_view: widget.ListViewWidget<@w>@w,
    pub status_badge: StatusBadgeWidget<@w>@w,
    pub actions: ActionBridge@w,
    pub metrics: SearchMetrics@w,
    pub theme: scene.Theme,
    pub width: i64,
    pub height: i64,
    pub geom: FrameGeometry,
    pub surface: raster.Surface,
    pub matches: Vec<i64>,
    pub selected_item_id: i64,
    pub query_gen: u64,
    pub searching: bool,
    pub closing: bool,
    pub last_edits: i64,
    pub stale_discarded: i64,
    pub stale_applied: i64,
    pub interleaved_inputs_during_search: i64,
    pub frames_rasterized: i64,
    pub full_frames: i64,
    pub dirty_frames: i64,
    pub last_dirty_cmds: i64,
    pub needs_full_repaint: bool,
    pub checksum_valid: bool,
    pub last_checksum: u64,
    pub zorder_clip_ok: bool,
    pub latency: LatencyHistogram,
}

impl<@w> IntegratedApp<@w> {
    pub fn new(
        items: Vec<CatalogItem>^,
        host: widget.WidgetHost<@w>@w,
        search_input: widget.TextInputWidget<@w>@w,
        io_filter: widget.CheckboxWidget<@w>@w,
        clear_button: widget.ButtonWidget<@w>@w,
        list_view: widget.ListViewWidget<@w>@w,
        status_badge: StatusBadgeWidget<@w>@w,
        actions: ActionBridge@w,
        metrics: SearchMetrics@w,
        width: i64,
        height: i64,
    ) -> IntegratedApp<@w> {
        let geom = compute_frame_geometry(width, height);
        let init_q = string.empty();
        let matches = filter_all_sync(items, init_q^, false);
        let surf = make_surface(geom.viewport.width, geom.viewport.height);
        return IntegratedApp {
            host: host,
            search_input: search_input,
            io_filter: io_filter,
            clear_button: clear_button,
            list_view: list_view,
            status_badge: status_badge,
            actions: actions,
            metrics: metrics,
            theme: scene.Theme.dark(),
            width: geom.viewport.width,
            height: geom.viewport.height,
            geom: geom,
            surface: surf,
            matches: matches,
            selected_item_id: -1,
            query_gen: 0u64,
            searching: false,
            closing: false,
            last_edits: 0,
            stale_discarded: 0,
            stale_applied: 0,
            interleaved_inputs_during_search: 0,
            frames_rasterized: 0,
            full_frames: 0,
            dirty_frames: 0,
            last_dirty_cmds: 0,
            needs_full_repaint: true,
            checksum_valid: false,
            last_checksum: 0u64,
            zorder_clip_ok: false,
            latency: LatencyHistogram.new(),
        };
    }

    pub fn is_gen_active(self^, gen: u64) -> bool with sync {
        return !self.closing && self.query_gen == gen;
    }

    pub fn match_count(self^) -> i64 {
        return self.matches.len();
    }

    pub fn clone_query(self^) -> string.String {
        return clone_string(self.search_input.text^);
    }

    pub fn clone_row_label(self^, row_idx: i64) -> string.String {
        return self.list_view.row_label_bytes(row_idx) match {
            Option.Some(b) => make_string(b),
            Option.None() => string.empty(),
        };
    }

    pub fn only_io(self^) -> bool {
        return self.io_filter.checked;
    }

    pub fn badge_visible_probe(self^) -> (i64, i64) {
        return (self.geom.badge_bounds.x + 4, self.geom.badge_bounds.y + 4);
    }

    pub fn badge_clipped_probe(self^) -> (i64, i64) {
        return (self.geom.badge_bounds.x + 132, self.geom.badge_bounds.y + 12);
    }

    pub fn search_input_center(self^) -> (i64, i64) {
        return (
            self.geom.search_box.x + 16,
            self.geom.search_box.y + self.geom.search_box.height / 2,
        );
    }

    pub fn clear_button_center(self^) -> (i64, i64) {
        return (
            self.geom.clear_button.x + self.geom.clear_button.width / 2,
            self.geom.clear_button.y + self.geom.clear_button.height / 2,
        );
    }

    pub fn list_view_center(self^) -> (i64, i64) {
        return (
            self.geom.list_view.x + 48,
            self.geom.list_view.y + self.geom.list_view.height / 2,
        );
    }

    pub fn list_row_center(self^, row_idx: i64) -> (i64, i64) {
        let rh = self.list_view.row_height;
        let sy = self.list_view.scroll_offset();
        return (
            self.geom.list_view.x + 32,
            self.geom.list_view.y + row_idx * rh - sy + rh / 2,
        );
    }
}

pub fn apply_layout<@w>(app: IntegratedApp<@w>@w) {
    let g = app.geom;
    let _ = app.host.set_widget_bounds(id_search_input(), g.search_box);
    let _ = app.host.set_widget_bounds(id_io_filter(), g.io_filter);
    let _ = app.host.set_widget_bounds(id_clear_button(), g.clear_button);
    let _ = app.host.set_widget_bounds(id_list_view(), g.list_view);
    let _ = app.host.set_widget_bounds(id_status_badge(), g.badge_bounds);
    let _ = app.host.set_widget_z_index(id_status_badge(), 50);
    let _ = app.host.set_widget_clip(id_status_badge(), g.badge_clip);
}

pub fn init_layout<@w>(app: IntegratedApp<@w>@w, items: Vec<CatalogItem>^) {
    let total = items.len();
    var ids: Vec<i64> = Vec.new();
    var labels: Vec<string.String> = Vec.new();
    let _ = ids.reserve(total);
    let _ = labels.reserve(total);
    var i: i64 = 0;
    while i < total {
        let item = items.at(i);
        ids.push(item.id);
        labels.push(clone_string(item.label^));
        i += 1;
    }
    app.list_view.bind_rows(ids, labels);
    app.selected_item_id = app.list_view.selected_item_id();
    apply_layout(app);
}

fn verify_zorder_and_clip_pixels<@w>(app: IntegratedApp<@w>@w) -> bool {
    let (vx, vy) = app.badge_visible_probe();
    let (cx, cy) = app.badge_clipped_probe();
    let expected_badge = if app.searching { badge_busy_color() } else { badge_idle_color() };

    let visible_px_ok = app.surface.pixel(vx, vy) match {
        .ok(c) => c.eq(expected_badge),
        .err(_) => false,
    };
    let clipped_px_ok = app.surface.pixel(cx, cy) match {
        .ok(c) => !c.eq(expected_badge) && !c.eq(badge_idle_color()) && !c.eq(badge_busy_color()),
        .err(_) => false,
    };
    let hit_vis_ok = input.hit_test(app.host.hit_regions.as_slice(), vx, vy) match {
        Option.Some(id) => id == id_status_badge(),
        Option.None() => false,
    };
    let hit_clip_ok = input.hit_test(app.host.hit_regions.as_slice(), cx, cy) match {
        Option.Some(id) => id == id_list_view(),
        Option.None() => false,
    };
    return visible_px_ok && clipped_px_ok && hit_vis_ok && hit_clip_ok;
}

fn render_unbound_list_surface(
    total_items: i64,
    row_height: i64,
    scroll_y: i64,
    selected: i64,
    rect: layout.Rect,
    viewport: layout.Rect,
    surf_w: i64,
    surf_h: i64,
) -> raster.Surface {
    var unbound_surf = make_surface(surf_w, surf_h);
    let _ = unbound_surf.clear(backdrop_color());
    cmp_scope: {
        let unbound_lv = widget.ListViewWidget.<@cmp_scope>.new(
            id_list_view(),
            total_items,
            row_height,
        )@cmp_scope;
        unbound_lv.scroll_y = scroll_y;
        unbound_lv.selected = selected;
        var cmp_host = widget.WidgetHost.<@cmp_scope>.new();
        let _ = cmp_host.mount_widget(unbound_lv);
        let _ = cmp_host.set_widget_bounds(id_list_view(), rect);
        cmp_host.paint(viewport);
        let _ = raster.rasterize_paint_list(unbound_surf~, cmp_host.paint_list^);
        cmp_host.unmount_all();
    }
    return unbound_surf;
}

// Verifies that the actual rasterized `app.surface` framebuffer pixels in row 0
// differ from an identical unbound `ListViewWidget` rendering synthetic `row_0`.
pub fn bound_list_differs_from_unbound<@w>(app: IntegratedApp<@w>@w) -> bool {
    if app.list_view.bound_row_count() <= 0 {
        return false;
    }
    let rect = app.geom.list_view;
    let unbound_surf = render_unbound_list_surface(
        app.list_view.total_items,
        app.list_view.row_height,
        app.list_view.scroll_y,
        app.list_view.selected,
        rect,
        app.geom.viewport,
        app.width,
        app.height,
    );

    let x0 = rect.x + 4;
    let x1 = if rect.x + 140 < rect.right() { rect.x + 140 } else { rect.right() };
    let y0 = rect.y + 2;
    let y1 = if rect.y + app.list_view.row_height - 2 < rect.bottom() {
        rect.y + app.list_view.row_height - 2;
    } else {
        rect.bottom();
    };
    var diff_pixels: i64 = 0;
    var py = y0;
    while py < y1 {
        var px = x0;
        while px < x1 {
            let a_ok = app.surface.pixel(px, py);
            let b_ok = unbound_surf.pixel(px, py);
            a_ok match {
                .ok(ca) => {
                    b_ok match {
                        .ok(cb) => {
                            if !ca.eq(cb) {
                                diff_pixels += 1;
                            }
                        }
                        .err(_) => {}
                    };
                }
                .err(_) => {}
            };
            px += 1;
        }
        py += 1;
    }
    return diff_pixels > 0;
}

fn sync_status_badge<@w>(app: IntegratedApp<@w>@w) {
    let next_label = format_badge_label(app.searching, app.matches.len());
    let changed = app.status_badge.searching != app.searching || !bytes_eq(string.as_bytes(app.status_badge.label^), string.as_bytes(next_label^));
    if changed {
        app.status_badge.searching = app.searching;
        app.status_badge.label = next_label;
        app.host.mark_dirty(app.geom.badge_clip);
    }
}

pub fn surface_checksum<@w>(app: IntegratedApp<@w>@w) -> u64 {
    if app.checksum_valid {
        return app.last_checksum;
    }
    let sum = app.surface.checksum();
    app.last_checksum = sum;
    app.checksum_valid = true;
    return sum;
}

pub fn paint_and_rasterize<@w>(app: IntegratedApp<@w>@w) -> u64 {
    app.status_badge.searching = app.searching;
    app.status_badge.label = format_badge_label(app.searching, app.matches.len());
    app.host.paint(app.geom.viewport);
    let _ = app.surface.clear(app.theme.bg);
    let _ = raster.rasterize_paint_list_no_checksum(app.surface~, app.host.paint_list^);
    app.needs_full_repaint = false;
    app.checksum_valid = false;
    app.last_checksum = 0u64;
    app.frames_rasterized += 1;
    app.full_frames += 1;
    app.zorder_clip_ok = verify_zorder_and_clip_pixels(app);
    return surface_checksum(app);
}

pub fn paint_incremental<@w>(app: IntegratedApp<@w>@w) -> i64 {
    if app.needs_full_repaint {
        app.status_badge.searching = app.searching;
        app.status_badge.label = format_badge_label(app.searching, app.matches.len());
        app.host.paint(app.geom.viewport);
        let _ = app.surface.clear(app.theme.bg);
        let executed = raster.rasterize_paint_list_no_checksum(app.surface~, app.host.paint_list^) match {
            .ok(n) => n,
            .err(_) => 0,
        };
        app.needs_full_repaint = false;
        app.checksum_valid = false;
        app.last_checksum = 0u64;
        app.last_dirty_cmds = executed;
        app.frames_rasterized += 1;
        app.full_frames += 1;
        app.zorder_clip_ok = verify_zorder_and_clip_pixels(app);
        return executed;
    }
    sync_status_badge(app);
    let executed = app.host.paint_dirty(app.surface~, app.theme.bg);
    app.last_dirty_cmds = executed;
    app.checksum_valid = false;
    app.last_checksum = 0u64;
    app.frames_rasterized += 1;
    app.dirty_frames += 1;
    app.zorder_clip_ok = verify_zorder_and_clip_pixels(app);
    return executed;
}

pub fn verify_dirty_matches_full_surface<@w>(app: IntegratedApp<@w>@w) -> bool {
    let dirty_sum = app.surface.checksum();
    var ref_surf = make_surface(app.width, app.height);
    let _ = ref_surf.clear(app.theme.bg);
    app.host.paint(app.geom.viewport);
    let full_sum = raster.rasterize_paint_list(ref_surf~, app.host.paint_list^) match {
        .ok(sum) => sum,
        .err(_) => 0u64,
    };
    app.last_checksum = dirty_sum;
    app.checksum_valid = true;
    return dirty_sum != 0u64 && dirty_sum == full_sum;
}

pub struct FullVsDirtyBench {
    pub full_p50_us: i64,
    pub full_p95_us: i64,
    pub dirty_p50_us: i64,
    pub dirty_p95_us: i64,
    pub pixel_match_ok: bool,
}

// Fair apples-to-apples 600x360 localized widget update benchmark:
// toggles hover state on `clear_button` (86x36) across 20 samples on the exact
// 600x360 surface, comparing pure full-frame rasterization (`rasterize_paint_list_no_checksum`,
// NO checksum inside timing) vs `WidgetHost.paint_dirty` (NO checksum inside timing),
// and verifying pixel-for-pixel equality on BOTH hovered and unhovered frames outside timing.
pub fn measure_full_vs_dirty_600x360<@w>(app: IntegratedApp<@w>@w) -> FullVsDirtyBench {
    let _ = paint_and_rasterize(app);
    let (bx, by) = app.clear_button_center();
    var full_hist = LatencyHistogram.new();
    var dirty_hist = LatencyHistogram.new();
    var i: i64 = 0;
    while i < 20 {
        let ev = if (i % 2) == 0 {
            input.InputEvent.PointerMove(bx, by);
        } else {
            input.InputEvent.PointerMove(2, 2);
        };
        let tf0 = time.monotonic_ns();
        let _ = widget.WidgetHost.<@w>.route_scoped(app.host, ev);
        app.host.paint(app.geom.viewport);
        let _ = app.surface.clear(app.theme.bg);
        let _ = raster.rasterize_paint_list_no_checksum(app.surface~, app.host.paint_list^);
        let tf1 = time.monotonic_ns();
        let full_ns = if tf1 >= tf0 { tf1 - tf0 } else { 0u64 };
        full_hist.record_frame(full_ns, false, app.surface.width, app.surface.height);
        i += 1;
    }

    let _ = paint_and_rasterize(app);
    var hover_on_ok = true;
    var hover_off_ok = true;
    i = 0;
    while i < 20 {
        let ev = if (i % 2) == 0 {
            input.InputEvent.PointerMove(bx, by);
        } else {
            input.InputEvent.PointerMove(2, 2);
        };
        let td0 = time.monotonic_ns();
        let _ = widget.WidgetHost.<@w>.route_scoped(app.host, ev);
        let _ = app.host.paint_dirty(app.surface~, app.theme.bg);
        let td1 = time.monotonic_ns();
        let dirty_ns = if td1 >= td0 { td1 - td0 } else { 0u64 };
        dirty_hist.record_frame(dirty_ns, false, app.surface.width, app.surface.height);
        // Verify pixel-for-pixel equality on intermediate hovered (i==0) and unhovered (i==19) frames outside timing
        if i == 0 {
            hover_on_ok = verify_dirty_matches_full_surface(app);
        } else if i == 19 {
            hover_off_ok = verify_dirty_matches_full_surface(app);
        }
        i += 1;
    }

    return FullVsDirtyBench {
        full_p50_us: full_hist.p50_us(),
        full_p95_us: full_hist.p95_us(),
        dirty_p50_us: dirty_hist.p50_us(),
        dirty_p95_us: dirty_hist.p95_us(),
        pixel_match_ok: hover_on_ok && hover_off_ok,
    };
}

pub fn dispatch_and_paint<@w>(
    app: IntegratedApp<@w>@w,
    event: input.InputEvent,
    search_delay_ms: u64,
) -> DispatchStep {
    let t0 = time.monotonic_ns();
    let was_searching = app.searching;
    let out = widget.WidgetHost.<@w>.route_scoped(app.host, event);
    let _ = out.run_callback();

    var start_search = false;
    if app.actions.clear_requested {
        app.actions.clear_requested = false;
        app.search_input.clear_text();
        app.io_filter.checked = false;
        app.last_edits = app.search_input.edits;
        app.host.mark_dirty(app.geom.search_box);
        app.host.mark_dirty(app.geom.io_filter);
        start_search = true;
    }
    if app.actions.filter_toggled {
        app.actions.filter_toggled = false;
        app.host.mark_dirty(app.geom.io_filter);
        start_search = true;
    }
    if app.search_input.edits != app.last_edits {
        app.last_edits = app.search_input.edits;
        app.host.mark_dirty(app.geom.search_box);
        start_search = true;
    }

    if was_searching {
        app.interleaved_inputs_during_search += 1;
    }

    if start_search {
        app.query_gen += 1u64;
        app.matches = Vec.new();
        app.searching = true;
        app.selected_item_id = -1;
        app.list_view.bind_rows(Vec.new(), Vec.new());
        app.list_view.scroll_y = 0;
        app.list_view.selected = -1;
        app.host.mark_dirty(app.geom.list_view);
        app.host.mark_dirty(app.geom.badge_clip);
    }

    app.selected_item_id = app.list_view.selected_item_id();

    let executed = paint_incremental(app);
    let t1 = time.monotonic_ns();
    let elapsed_ns = if t1 >= t0 { t1 - t0 } else { 0u64 };
    app.latency.record_frame(elapsed_ns, was_searching, app.surface.width, app.surface.height);

    return DispatchStep {
        handled: out.handled,
        start_search: start_search,
        search_gen: app.query_gen,
        search_delay_ms: search_delay_ms,
        executed_cmds: executed,
        checksum: 0u64,
    };
}

pub fn resolve_client_pointer<@w>(
    app: IntegratedApp<@w>@w,
    ev: ClientPointerEvent,
) -> input.InputEvent {
    let (lx, ly) = client_to_logical(
        ev.client_x,
        ev.client_y,
        ev.client_w,
        ev.client_h,
        app.surface.width,
        app.surface.height,
    );
    ev.kind match {
        ClientPointerKind.Move() => {
            return input.InputEvent.PointerMove(lx, ly);
        }
        ClientPointerKind.Down(button) => {
            return input.InputEvent.PointerDown(lx, ly, button);
        }
        ClientPointerKind.Up(button) => {
            return input.InputEvent.PointerUp(lx, ly, button);
        }
    };
}

pub fn dispatch_client_pointer_and_paint<@w>(
    app: IntegratedApp<@w>@w,
    ev: ClientPointerEvent,
    search_delay_ms: u64,
) -> DispatchStep {
    let logical_ev = resolve_client_pointer(app, ev);
    return dispatch_and_paint(app, logical_ev, search_delay_ms);
}

pub fn apply_search_chunk<@w>(
    app: IntegratedApp<@w>@w,
    gen: u64,
    chunk: SearchChunk,
    done: bool,
) -> bool {
    if app.closing || gen != app.query_gen {
        app.stale_discarded += 1;
        return false;
    }
    var i: i64 = 0;
    while i < chunk.ids.len() {
        let id: i64 = chunk.ids.at(i).*;
        app.matches.push(id);
        i += 1;
    }
    app.list_view.append_bound_rows(chunk.ids, chunk.labels);
    if done {
        app.searching = false;
    }
    app.selected_item_id = app.list_view.selected_item_id();
    app.host.mark_dirty(app.geom.list_view);
    app.host.mark_dirty(app.geom.badge_clip);
    let _ = paint_incremental(app);
    return true;
}

pub fn resize_and_paint<@w>(
    app: IntegratedApp<@w>@w,
    new_w: i64,
    new_h: i64,
) -> u64 {
    let next_geom = compute_frame_geometry(new_w, new_h);
    app.geom = next_geom;
    if next_geom.viewport.width != app.width || next_geom.viewport.height != app.height {
        app.width = next_geom.viewport.width;
        app.height = next_geom.viewport.height;
        app.surface = make_surface(app.width, app.height);
    }
    app.needs_full_repaint = true;
    apply_layout(app);
    return paint_and_rasterize(app);
}

// Converts the RGBA software `Surface` pixels into a top-down 32-bit BGRA buffer
// ready for Win32 GDI `StretchDIBits`.
pub fn export_bgra_pixels<@w>(app: IntegratedApp<@w>@w) -> Vec<u8> {
    let src = app.surface.pixels.as_slice();
    let total = src.len();
    var out: Vec<u8> = Vec.new();
    let _ = out.reserve(total);
    var i: i64 = 0;
    while i + 3 < total {
        out.push(src[i + 2]);
        out.push(src[i + 1]);
        out.push(src[i]);
        out.push(src[i + 3]);
        i += 4;
    }
    return out;
}

pub fn begin_close<@w>(app: IntegratedApp<@w>@w) {
    app.closing = true;
}

pub fn unmount_all<@w>(app: IntegratedApp<@w>@w) {
    app.host.unmount_all();
}
