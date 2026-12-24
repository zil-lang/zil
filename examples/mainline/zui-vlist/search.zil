// Chunked async search engine running inside `serial @w {}` with direct
// `(dyn Fn^)@w` callbacks, monotonic `query_gen` superseding, and
// cooperative cancellation (`yield_now`, `sleep_ms`, `is_cancelled()`).
// Zero `Chan<SearchUpdate>`, zero atomics, and zero locks.

import std.string;
import std.task;
import model;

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

    pub fn started(self^) -> i64 {
        return self.tasks_started;
    }

    pub fn finished(self^) -> i64 {
        return self.tasks_finished;
    }

    pub fn cancelled(self^) -> i64 {
        return self.tasks_cancelled;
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

pub fn matches_query(item: model.CatalogItem^, query: string.String^) -> bool {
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

pub struct SearchRequest {
    pub gen: u64,
    pub query: string.String,
    pub delay_ms: u64,
}

// Scans `catalog.items` in chunks of `chunk_size`, releasing the `serial @w` execution token
// at every `yield_now()` / `sleep_ms()` so UI events stay immediately responsive and
// can supersede or cancel in-flight searches without channels or atomics.
// Returns `true` if completed for `req.gen`, or `false` if cancelled/superseded.
pub fn run_chunked_search<@w, @a>(
    req: SearchRequest,
    catalog: model.Catalog@a,
    is_gen_active: (dyn Fn^(u64) -> bool)@w,
    on_chunk: (dyn Fn^(u64, Vec<i64>, bool) -> bool)@w,
    metrics: SearchMetrics@w,
    chunk_size: i64,
) -> bool {
    let gen = req.gen;
    let query = req.query;
    let chunk_delay_ms = req.delay_ms;
    metrics.tasks_started += 1;
    var aborted: bool = false;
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
        var batch: Vec<i64> = Vec.new();
        var idx = cursor;
        while idx < end {
            let item = catalog.items.at(idx);
            if matches_query(item, query^) {
                batch.push(item.id);
            }
            idx += 1;
        }

        if is_cancelled() || !is_gen_active(gen) {
            aborted = true;
            return false;
        }

        let is_done = end == total;
        if !on_chunk(gen, batch, is_done) {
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

// Synchronous helper for full-catalog initial population (empty query) or
// instant filtering in single-threaded hosts.
pub fn filter_all_sync(items: Vec<model.CatalogItem>^, query: string.String^) -> Vec<i64> {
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
