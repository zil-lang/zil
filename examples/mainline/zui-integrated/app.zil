// Shared ZUI integrated application controller (`IntegratedApp<@app, @w>`)
// unifying standard ZUI widgets (`std.ui_widget`, `std.ui_layout`, `std.ui_raster`,
// `std.ui_input`), cooperative `serial @w {}` concurrency, chunked 10,000-item
// background search, full software RGBA rasterization, Z-order/clip verification,
// and real `std.time.monotonic_ns` input-to-paint latency measurement.
//
// Zero `Atomic*`, zero `Cell`, zero `Mutex`, and zero `SearchUpdate` channels
// inside the UI/search domain.

import std.int
import std.string
import std.task
import std.time
import std.ui_input as input
import std.ui_layout as layout
import std.ui_raster as raster
import std.ui_widget as widget

pub fn dataset_size() -> i64 { return 10000 }
pub fn string_byte_limit() -> i64 { return 128 }
pub fn default_width() -> i64 { return 600 }
pub fn default_height() -> i64 { return 360 }

pub fn id_search_input() -> i64 { return 1 }
pub fn id_io_filter() -> i64 { return 2 }
pub fn id_clear_button() -> i64 { return 3 }
pub fn id_list_view() -> i64 { return 4 }
pub fn id_status_badge() -> i64 { return 5 }

pub fn backdrop_color() -> raster.Color {
    return raster.Color.rgb(232u8, 236u8, 242u8)
}

pub fn badge_idle_color() -> raster.Color {
    return raster.Color.rgb(46u8, 160u8, 96u8)
}

pub fn badge_busy_color() -> raster.Color {
    return raster.Color.rgb(240u8, 180u8, 48u8)
}

pub fn make_string(bytes: [u8]^) -> string.String {
    string.from_utf8(bytes, string_byte_limit()) match {
        .ok(s) => { return s }
        .err(_) => { return string.empty() }
    }
}

pub fn clone_string(src: string.String^) -> string.String {
    string.clone(src, string_byte_limit()) match {
        .ok(s) => { return s }
        .err(_) => { return string.empty() }
    }
}

pub fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() {
        return false
    }
    var i: i64 = 0
    while i < a.len() {
        if a[i] != b[i] {
            return false
        }
        i += 1
    }
    return true
}

pub fn string_eq_bytes(value: string.String^, expected: [u8]^) -> bool {
    return bytes_eq(string.as_bytes(value), expected)
}

pub fn append_i64(dst: string.String~, value: i64) {
    let dec = int.format_i64(value)
    let _ = string.append(dst, dec.bytes[0..dec.len]^, string_byte_limit())
}

// ---------------------------------------------------------------------------
// Catalog & Chunked Async Search
// ---------------------------------------------------------------------------

pub struct CatalogItem {
    pub id: i64;
    pub category: i32;
    pub label: string.String;
}

pub struct Catalog {
    pub items: Vec<CatalogItem>;
}

pub fn build_catalog(count: i64) -> Vec<CatalogItem> {
    var items: Vec<CatalogItem> = Vec.new()
    let _ = items.reserve(count)
    var i: i64 = 0
    while i < count {
        let cat = i32(i % 4)
        var label = string.empty()
        let _ = string.reserve(label~, 24, string_byte_limit())
        let _ = string.append(label~, "item_", string_byte_limit())
        append_i64(label~, i)
        if cat == 0 {
            let _ = string.append(label~, " [ui]", string_byte_limit())
        } else if cat == 1 {
            let _ = string.append(label~, " [net]", string_byte_limit())
        } else if cat == 2 {
            let _ = string.append(label~, " [io]", string_byte_limit())
        } else {
            let _ = string.append(label~, " [sys]", string_byte_limit())
        }
        items.push(CatalogItem {
            id: i,
            category: cat,
            label: label,
        })
        i += 1
    }
    return items
}

fn is_all_ascii_digits(bytes: [u8]^) -> bool {
    if bytes.len() == 0 {
        return false
    }
    var i: i64 = 0
    while i < bytes.len() {
        let b = bytes[i]
        if b < 48u8 || b > 57u8 {
            return false
        }
        i += 1
    }
    return true
}

fn has_item_prefix_digits(label_bytes: [u8]^, digits: [u8]^) -> bool {
    if label_bytes.len() < 5 + digits.len() {
        return false
    }
    if label_bytes[0] != 105u8 || label_bytes[1] != 116u8 || label_bytes[2] != 101u8 || label_bytes[3] != 109u8 || label_bytes[4] != 95u8 {
        return false
    }
    var i: i64 = 0
    while i < digits.len() {
        if label_bytes[5 + i] != digits[i] {
            return false
        }
        i += 1
    }
    return true
}

pub fn matches_predicate(item: CatalogItem^, query: string.String^, only_io: bool) -> bool {
    if only_io && item.category != 2 {
        return false
    }
    if string.is_empty(query) {
        return true
    }
    let q_bytes = string.as_bytes(query)
    if is_all_ascii_digits(q_bytes) {
        return has_item_prefix_digits(string.as_bytes(item.label^), q_bytes)
    }
    let hay = string.as_str(item.label^)
    let needle = string.as_str(query)
    return string.str_contains(hay, needle)
}

pub fn filter_all_sync(
    items: Vec<CatalogItem>^,
    query: string.String^,
    only_io: bool,
) -> Vec<i64> {
    var out: Vec<i64> = Vec.new()
    let total = items.len()
    if !only_io && string.is_empty(query) {
        let _ = out.reserve(total)
        var i: i64 = 0
        while i < total {
            out.push(items.at(i).id)
            i += 1
        }
        return out
    }
    var i: i64 = 0
    while i < total {
        let item = items.at(i)
        if matches_predicate(item, query, only_io) {
            out.push(item.id)
        }
        i += 1
    }
    return out
}

pub struct SearchMetrics {
    pub tasks_started: i64;
    pub tasks_finished: i64;
    pub tasks_cancelled: i64;
}

impl SearchMetrics {
    pub fn new() -> SearchMetrics {
        return SearchMetrics {
            tasks_started: 0,
            tasks_finished: 0,
            tasks_cancelled: 0,
        }
    }
}

pub struct SearchRequest {
    pub gen: u64;
    pub query: string.String;
    pub only_io: bool;
    pub delay_ms: u64;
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

pub fn run_chunked_search<@w, @a>(
    req: SearchRequest,
    catalog: Catalog@a,
    is_gen_active: (dyn Fn^(u64) -> bool)@w,
    on_chunk: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w,
    metrics: SearchMetrics@w,
    chunk_size: i64,
) -> bool {
    let gen = req.gen
    let query = req.query
    let only_io = req.only_io
    let chunk_delay_ms = req.delay_ms
    metrics.tasks_started += 1
    var aborted = false
    defer {
        if aborted || is_cancelled() {
            metrics.tasks_cancelled += 1
        }
        metrics.tasks_finished += 1
    }

    let total = catalog.items.len()
    let step = if chunk_size > 0 { chunk_size } else { 500 }
    var cursor: i64 = 0

    while cursor < total {
        if is_cancelled() || !is_gen_active(gen) {
            aborted = true
            return false
        }

        let end = if cursor + step < total { cursor + step } else { total }
        var batch: Vec<i64> = Vec.new()
        var idx = cursor
        while idx < end {
            let item = catalog.items.at(idx)
            if matches_predicate(item, query^, only_io) {
                batch.push(item.id)
            }
            idx += 1
        }

        if is_cancelled() || !is_gen_active(gen) {
            aborted = true
            return false
        }

        let is_done = end == total
        if !on_chunk(gen, batch, is_done) {
            aborted = true
            return false
        }

        cursor = end
        if cursor < total {
            yield_now()
            if chunk_delay_ms > 0u64 {
                task.sleep_ms(chunk_delay_ms)
            }
        }
    }

    return true
}

// ---------------------------------------------------------------------------
// Latency Histogram (`std.time.monotonic_ns`)
// ---------------------------------------------------------------------------

pub struct LatencyHistogram {
    pub samples_ns: Vec<u64>;
    pub samples_idle: i64;
    pub samples_during_search: i64;
}

impl LatencyHistogram {
    pub fn new() -> LatencyHistogram {
        return LatencyHistogram {
            samples_ns: Vec.new(),
            samples_idle: 0,
            samples_during_search: 0,
        }
    }

    pub fn record(self~, elapsed_ns: u64, during_search: bool) {
        self.samples_ns.push(elapsed_ns)
        if during_search {
            self.samples_during_search += 1
        } else {
            self.samples_idle += 1
        }
    }

    pub fn count(self^) -> i64 {
        return self.samples_ns.len()
    }

    pub fn percentile_us(self^, pct: i64) -> i64 {
        let n = self.samples_ns.len()
        if n <= 0 {
            return 0
        }
        var sorted: Vec<u64> = Vec.new()
        let _ = sorted.reserve(n)
        var i: i64 = 0
        while i < n {
            sorted.push(self.samples_ns.at(i).*)
            i += 1
        }
        var pos: i64 = 1
        while pos < n {
            let key = sorted.at(pos).*
            var j = pos - 1
            while j >= 0 && sorted.at(j).* > key {
                let prev = sorted.at(j).*
                sorted.at_mut(j + 1).* = prev
                j -= 1
            }
            sorted.at_mut(j + 1).* = key
            pos += 1
        }
        var rank = (pct * n + 99) / 100 - 1
        if rank < 0 {
            rank = 0
        }
        if rank >= n {
            rank = n - 1
        }
        return i64(sorted.at(rank).* / 1000u64)
    }

    pub fn p50_us(self^) -> i64 {
        return self.percentile_us(50)
    }

    pub fn p95_us(self^) -> i64 {
        return self.percentile_us(95)
    }
}

// ---------------------------------------------------------------------------
// Overlaid Clipped Status Badge Widget (`z_order` + `clip` consistency)
// ---------------------------------------------------------------------------

pub struct StatusBadgeWidget<@w> {
    pub id: i64;
    pub label: string.String;
    pub bounds: layout.Rect;
    pub searching: bool;
    pub mounted: bool;
    pub clicks: i64;
    pub on_click: Option<(dyn Fn^() -> void)@w>;
}

impl<@w> StatusBadgeWidget<@w> {
    pub fn with_callback(
        id: i64,
        label: [u8]^,
        on_click: (dyn Fn^() -> void)@w,
    ) -> StatusBadgeWidget<@w> {
        return StatusBadgeWidget {
            id: id,
            label: make_string(label),
            bounds: layout.Rect.empty(),
            searching: false,
            mounted: false,
            clicks: 0,
            on_click: Option.Some(on_click),
        }
    }
}

impl<@w> widget.UiWidget<@w> for StatusBadgeWidget<@w> {
    fn widget_id(self^) -> i64 with sync {
        return self.id
    }

    fn bounds(self^) -> layout.Rect with sync {
        return self.bounds
    }

    fn is_focusable(self^) -> bool with sync {
        return false
    }

    fn is_mounted(self^) -> bool with sync {
        return self.mounted
    }

    fn set_focused(self~, _focused: bool) with sync {}

    fn mount(self~) -> bool with sync {
        if self.mounted {
            return false
        }
        self.mounted = true
        return true
    }

    fn unmount(self~) -> bool with sync {
        if !self.mounted {
            return false
        }
        self.mounted = false
        return true
    }

    fn measure(self^, available: widget.Size) -> widget.Size with sync {
        let w = if available.width > 0 && 156 > available.width { available.width } else { 156 }
        let h = if available.height > 0 && 24 > available.height { available.height } else { 24 }
        return widget.Size.new(w, h)
    }

    fn layout(self~, bounds: layout.Rect) with sync {
        self.bounds = bounds
    }

    fn paint(self^, list: raster.PaintList~, _focused: bool) with sync {
        let bg = if self.searching { badge_busy_color() } else { badge_idle_color() }
        let border = raster.Color.rgb(24u8, 40u8, 32u8)
        let fg = raster.Color.rgb(255u8, 255u8, 255u8)
        list.fill_rect(self.bounds, bg, false)
        list.stroke_rect(self.bounds, border, 1, false)
        let inner_w = if self.bounds.width > 12 { self.bounds.width - 12 } else { 0 }
        let inner_h = if self.bounds.height > 8 { self.bounds.height - 8 } else { 0 }
        let inner = layout.Rect.new(self.bounds.x + 8, self.bounds.y + 6, inner_w, inner_h)
        list.draw_text_bytes(inner, string.as_bytes(self.label^), fg)
    }

    fn handle_event(self~, event: input.InputEvent, _focused: bool) -> widget.EventOutcome<@w> with sync {
        event match {
            input.InputEvent.PointerDown(x, y, button) => {
                if button == 0 && self.bounds.contains(x, y) {
                    self.clicks += 1
                    return widget.EventOutcome.with_callback(true, false, self.on_click)
                }
                return widget.EventOutcome.ignored()
            }
            _ => {
                return widget.EventOutcome.ignored()
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Flex Layout Geometry & Action Bridge
// ---------------------------------------------------------------------------

pub struct FrameGeometry {
    pub viewport: layout.Rect;
    pub toolbar: layout.Rect;
    pub search_box: layout.Rect;
    pub io_filter: layout.Rect;
    pub clear_button: layout.Rect;
    pub list_view: layout.Rect;
    pub badge_bounds: layout.Rect;
    pub badge_clip: layout.Rect;
}

pub fn compute_frame_geometry(width: i64, height: i64) -> FrameGeometry {
    let safe_w = if width >= 420 { width } else { 420 }
    let safe_h = if height >= 260 { height } else { 260 }
    let viewport = layout.Rect.new(0, 0, safe_w, safe_h)
    let inner = viewport.inset(layout.Insets.all(10)) match {
        .ok(r) => r,
        .err(_) => viewport,
    }

    let col_items = [
        layout.FlexItem.fixed(36),
        layout.FlexItem.flexible(120, 4096, 1, 240),
    ]
    var col_out = [layout.Rect.empty(), layout.Rect.empty()]
    let _ = layout.layout_flex(
        inner,
        layout.FlexAxis.Column,
        col_items[..]^,
        8,
        layout.Align.Start,
        layout.Align.Stretch,
        col_out[..]~,
    )
    let toolbar = col_out[0]
    let list_view = col_out[1]

    let row_items = [
        layout.FlexItem.flexible(160, 4096, 1, 240),
        layout.FlexItem.fixed(118),
        layout.FlexItem.fixed(86),
    ]
    var row_out = [layout.Rect.empty(), layout.Rect.empty(), layout.Rect.empty()]
    let _ = layout.layout_flex(
        toolbar,
        layout.FlexAxis.Row,
        row_items[..]^,
        8,
        layout.Align.Start,
        layout.Align.Stretch,
        row_out[..]~,
    )

    // Overlay badge overlaps top-right of `list_view` with a custom clip cutting
    // off its rightmost 40px so both paint clipping and pointer fall-through are verified.
    let badge_w: i64 = 156
    let badge_h: i64 = 24
    let badge_clip_w: i64 = 116
    var badge_x = list_view.right() - 172
    if badge_x < list_view.x + 80 {
        badge_x = list_view.x + 80
    }
    let badge_y = list_view.y + 6
    let badge_bounds = layout.Rect.new(badge_x, badge_y, badge_w, badge_h)
    let badge_clip = layout.Rect.new(badge_x, badge_y, badge_clip_w, badge_h)

    return FrameGeometry {
        viewport: viewport,
        toolbar: toolbar,
        search_box: row_out[0],
        io_filter: row_out[1],
        clear_button: row_out[2],
        list_view: list_view,
        badge_bounds: badge_bounds,
        badge_clip: badge_clip,
    }
}

// Plain `@w`-resident callback flags mutated directly by `(dyn Fn^() -> void)@w`
// inside `serial @w {}` — zero `Cell`, zero `Mutex`, zero `Atomic*`.
pub struct ActionBridge {
    pub filter_toggled: bool;
    pub clear_requested: bool;
    pub toggle_callbacks: i64;
    pub clear_callbacks: i64;
    pub badge_callbacks: i64;
}

impl ActionBridge {
    pub fn new() -> ActionBridge {
        return ActionBridge {
            filter_toggled: false,
            clear_requested: false,
            toggle_callbacks: 0,
            clear_callbacks: 0,
            badge_callbacks: 0,
        }
    }
}

pub struct DispatchStep {
    pub handled: bool;
    pub start_search: bool;
    pub search_gen: u64;
    pub search_delay_ms: u64;
    pub checksum: u64;
}

fn format_badge_label(searching: bool, match_count: i64) -> string.String {
    if searching {
        return make_string("Searching...")
    }
    var s = string.empty()
    append_i64(s~, match_count)
    let _ = string.append(s~, " items", string_byte_limit())
    return s
}

pub fn format_title_text(query: string.String^, only_io: bool, searching: bool, match_count: i64) -> string.String {
    var s = make_string("ZIL ZUI Integrated - ")
    if string.is_empty(query) {
        let _ = string.append(s~, "All", string_byte_limit())
    } else {
        let _ = string.append(s~, "\"", string_byte_limit())
        let _ = string.append(s~, string.as_bytes(query), string_byte_limit())
        let _ = string.append(s~, "\"", string_byte_limit())
    }
    if only_io {
        let _ = string.append(s~, " [io]", string_byte_limit())
    }
    let _ = string.append(s~, " (", string_byte_limit())
    if searching {
        let _ = string.append(s~, "Searching...", string_byte_limit())
    } else {
        append_i64(s~, match_count)
        let _ = string.append(s~, " matches", string_byte_limit())
    }
    let _ = string.append(s~, ")", string_byte_limit())
    return s
}

fn make_surface(width: i64, height: i64) -> raster.Surface {
    raster.Surface.new(width, height) match {
        .ok(s) => { return s }
        .err(_) => {
            raster.Surface.new(420, 260) match {
                .ok(fallback) => { return fallback }
                .err(_) => { loop {} }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// IntegratedApp<@w>
// ---------------------------------------------------------------------------

pub struct IntegratedApp<@w> {
    pub host: widget.WidgetHost<@w>@w;
    pub search_input: widget.TextInputWidget<@w>@w;
    pub io_filter: widget.CheckboxWidget<@w>@w;
    pub clear_button: widget.ButtonWidget<@w>@w;
    pub list_view: widget.ListViewWidget<@w>@w;
    pub status_badge: StatusBadgeWidget<@w>@w;
    pub actions: ActionBridge@w;
    pub metrics: SearchMetrics@w;
    pub width: i64;
    pub height: i64;
    pub geom: FrameGeometry;
    pub surface: raster.Surface;
    pub matches: Vec<i64>;
    pub query_gen: u64;
    pub searching: bool;
    pub closing: bool;
    pub last_edits: i64;
    pub stale_discarded: i64;
    pub stale_applied: i64;
    pub interleaved_inputs_during_search: i64;
    pub frames_rasterized: i64;
    pub last_checksum: u64;
    pub zorder_clip_ok: bool;
    pub latency: LatencyHistogram;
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
        let geom = compute_frame_geometry(width, height)
        let init_q = string.empty()
        let matches = filter_all_sync(items, init_q^, false)
        let surf = make_surface(geom.viewport.width, geom.viewport.height)
        return IntegratedApp {
            host: host,
            search_input: search_input,
            io_filter: io_filter,
            clear_button: clear_button,
            list_view: list_view,
            status_badge: status_badge,
            actions: actions,
            metrics: metrics,
            width: geom.viewport.width,
            height: geom.viewport.height,
            geom: geom,
            surface: surf,
            matches: matches,
            query_gen: 0u64,
            searching: false,
            closing: false,
            last_edits: 0,
            stale_discarded: 0,
            stale_applied: 0,
            interleaved_inputs_during_search: 0,
            frames_rasterized: 0,
            last_checksum: 0u64,
            zorder_clip_ok: false,
            latency: LatencyHistogram.new(),
        }
    }

    pub fn is_gen_active(self^, gen: u64) -> bool with sync {
        return !self.closing && self.query_gen == gen
    }

    pub fn match_count(self^) -> i64 {
        return self.matches.len()
    }

    pub fn clone_query(self^) -> string.String {
        return clone_string(self.search_input.text^)
    }

    pub fn only_io(self^) -> bool {
        return self.io_filter.checked
    }

    pub fn badge_visible_probe(self^) -> (i64, i64) {
        return (self.geom.badge_bounds.x + 4, self.geom.badge_bounds.y + 4)
    }

    pub fn badge_clipped_probe(self^) -> (i64, i64) {
        return (self.geom.badge_bounds.x + 132, self.geom.badge_bounds.y + 12)
    }

    pub fn search_input_center(self^) -> (i64, i64) {
        return (
            self.geom.search_box.x + 16,
            self.geom.search_box.y + self.geom.search_box.height / 2,
        )
    }

    pub fn clear_button_center(self^) -> (i64, i64) {
        return (
            self.geom.clear_button.x + self.geom.clear_button.width / 2,
            self.geom.clear_button.y + self.geom.clear_button.height / 2,
        )
    }

    pub fn list_view_center(self^) -> (i64, i64) {
        return (
            self.geom.list_view.x + 48,
            self.geom.list_view.y + self.geom.list_view.height / 2,
        )
    }
}

pub fn apply_layout<@w>(app: IntegratedApp<@w>@w) {
    let g = app.geom
    let _ = app.host.set_widget_bounds(id_search_input(), g.search_box)
    let _ = app.host.set_widget_bounds(id_io_filter(), g.io_filter)
    let _ = app.host.set_widget_bounds(id_clear_button(), g.clear_button)
    let _ = app.host.set_widget_bounds(id_list_view(), g.list_view)
    let _ = app.host.set_widget_bounds(id_status_badge(), g.badge_bounds)
    let _ = app.host.set_widget_z_index(id_status_badge(), 50)
    let _ = app.host.set_widget_clip(id_status_badge(), g.badge_clip)
}

pub fn init_layout<@w>(app: IntegratedApp<@w>@w) {
    app.list_view.total_items = app.matches.len()
    apply_layout(app)
}

fn verify_zorder_and_clip_pixels<@w>(app: IntegratedApp<@w>@w) -> bool {
    let (vx, vy) = app.badge_visible_probe()
    let (cx, cy) = app.badge_clipped_probe()
    let expected_badge = if app.searching { badge_busy_color() } else { badge_idle_color() }

    let visible_px_ok = app.surface.pixel(vx, vy) match {
        .ok(c) => c.eq(expected_badge),
        .err(_) => false,
    }
    let clipped_px_ok = app.surface.pixel(cx, cy) match {
        .ok(c) => !c.eq(expected_badge) && !c.eq(badge_idle_color()) && !c.eq(badge_busy_color()),
        .err(_) => false,
    }
    let hit_vis_ok = input.hit_test(app.host.hit_regions.as_slice(), vx, vy) match {
        Option.Some(id) => id == id_status_badge(),
        Option.None() => false,
    }
    let hit_clip_ok = input.hit_test(app.host.hit_regions.as_slice(), cx, cy) match {
        Option.Some(id) => id == id_list_view(),
        Option.None() => false,
    }
    return visible_px_ok && clipped_px_ok && hit_vis_ok && hit_clip_ok
}

pub fn paint_and_rasterize<@w>(app: IntegratedApp<@w>@w) -> u64 {
    app.status_badge.searching = app.searching
    app.status_badge.label = format_badge_label(app.searching, app.matches.len())
    app.host.paint(app.geom.viewport)
    let _ = app.surface.clear(backdrop_color())
    let w = app.surface.width
    let h = app.surface.height
    let stride = app.surface.stride
    let checksum = raster.rasterize_paint_list_into(
        app.surface.pixels.as_mut_slice(),
        w,
        h,
        stride,
        app.host.paint_list^,
    ) match {
        .ok(sum) => sum,
        .err(_) => 0u64,
    }
    app.frames_rasterized += 1
    app.last_checksum = checksum
    app.zorder_clip_ok = verify_zorder_and_clip_pixels(app)
    return checksum
}

pub fn dispatch_and_paint<@w>(
    app: IntegratedApp<@w>@w,
    event: input.InputEvent,
    search_delay_ms: u64,
) -> DispatchStep {
    let t0 = time.monotonic_ns()
    let was_searching = app.searching
    let out = widget.WidgetHost::<@w>.route_scoped(app.host, event)
    let _ = out.run_callback()

    var start_search = false
    if app.actions.clear_requested {
        app.actions.clear_requested = false
        string.clear(app.search_input.text~)
        app.search_input.cursor = 0
        app.search_input.edits += 1
        app.io_filter.checked = false
        app.last_edits = app.search_input.edits
        start_search = true
    }
    if app.actions.filter_toggled {
        app.actions.filter_toggled = false
        start_search = true
    }
    if app.search_input.edits != app.last_edits {
        app.last_edits = app.search_input.edits
        start_search = true
    }

    if was_searching {
        app.interleaved_inputs_during_search += 1
    }

    if start_search {
        app.query_gen += 1u64
        app.matches = Vec.new()
        app.searching = true
        app.list_view.total_items = 0
        app.list_view.scroll_y = 0
        app.list_view.selected = -1
        let _ = app.host.set_widget_bounds(id_list_view(), app.geom.list_view)
    }

    let checksum = paint_and_rasterize(app)
    let t1 = time.monotonic_ns()
    let elapsed_ns = if t1 >= t0 { t1 - t0 } else { 0u64 }
    app.latency.record(elapsed_ns, was_searching)

    return DispatchStep {
        handled: out.handled,
        start_search: start_search,
        search_gen: app.query_gen,
        search_delay_ms: search_delay_ms,
        checksum: checksum,
    }
}

pub fn apply_search_chunk<@w>(
    app: IntegratedApp<@w>@w,
    gen: u64,
    batch: Vec<i64>,
    done: bool,
) -> bool {
    if app.closing || gen != app.query_gen {
        app.stale_discarded += 1
        return false
    }
    var i: i64 = 0
    while i < batch.len() {
        let id: i64 = batch.at(i).*
        app.matches.push(id)
        i += 1
    }
    if done {
        app.searching = false
    }
    app.list_view.total_items = app.matches.len()
    let _ = app.host.set_widget_bounds(id_list_view(), app.geom.list_view)
    let _ = paint_and_rasterize(app)
    return true
}

pub fn resize_and_paint<@w>(
    app: IntegratedApp<@w>@w,
    new_w: i64,
    new_h: i64,
) -> u64 {
    let next_geom = compute_frame_geometry(new_w, new_h)
    app.geom = next_geom
    if next_geom.viewport.width != app.width || next_geom.viewport.height != app.height {
        app.width = next_geom.viewport.width
        app.height = next_geom.viewport.height
        app.surface = make_surface(app.width, app.height)
    }
    apply_layout(app)
    return paint_and_rasterize(app)
}

// Converts the RGBA software `Surface` pixels into a top-down 32-bit BGRA buffer
// ready for Win32 GDI `StretchDIBits`.
pub fn export_bgra_pixels<@w>(app: IntegratedApp<@w>@w) -> Vec<u8> {
    let src = app.surface.pixels.as_slice()
    let total = src.len()
    var out: Vec<u8> = Vec.new()
    let _ = out.reserve(total)
    var i: i64 = 0
    while i + 3 < total {
        out.push(src[i + 2])
        out.push(src[i + 1])
        out.push(src[i])
        out.push(src[i + 3])
        i += 4
    }
    return out
}

pub fn begin_close<@w>(app: IntegratedApp<@w>@w) {
    app.closing = true
}

pub fn unmount_all<@w>(app: IntegratedApp<@w>@w) {
    app.host.unmount_all()
}
