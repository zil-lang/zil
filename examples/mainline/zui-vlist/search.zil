// Chunked async search engine using `std.task` (`Chan`, `sleep_ms`, `yield_now`,
// `is_cancelled()`) with monotonic `query_gen` superseding and cooperative cancellation.

import std.string
import std.task
import model

pub struct SearchUpdate {
    pub gen: u64;
    pub scanned: i64;
    pub total: i64;
    pub done: bool;
    pub matches: Vec<i64>;
}

pub struct SearchMetrics {
    pub tasks_started: AtomicI64;
    pub tasks_finished: AtomicI64;
    pub tasks_cancelled: AtomicI64;
}

impl SearchMetrics {
    pub fn new() -> SearchMetrics {
        return SearchMetrics {
            tasks_started: AtomicI64.new(0i64),
            tasks_finished: AtomicI64.new(0i64),
            tasks_cancelled: AtomicI64.new(0i64),
        }
    }

    pub fn started(self^) -> i64 {
        return atomic_load_ordered(self.tasks_started^, MemoryOrder.Acquire)
    }

    pub fn finished(self^) -> i64 {
        return atomic_load_ordered(self.tasks_finished^, MemoryOrder.Acquire)
    }

    pub fn cancelled(self^) -> i64 {
        return atomic_load_ordered(self.tasks_cancelled^, MemoryOrder.Acquire)
    }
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

pub fn matches_query(item: model.CatalogItem^, query: string.String^) -> bool {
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

fn should_abort(gen: u64, active_gen: AtomicI64^, shutdown_flag: AtomicI32^) -> bool {
    if is_cancelled() {
        return true
    }
    if atomic_load_ordered(shutdown_flag, MemoryOrder.Acquire) != 0 {
        return true
    }
    let cur = u64(atomic_load_ordered(active_gen, MemoryOrder.Acquire))
    return cur != gen
}

// Scans `items` in chunks of `chunk_size`, yielding cooperatively between chunks so the
// UI event loop remains responsive and can supersede or cancel in-flight searches.
// Returns `true` if completed for `gen`, or `false` if cancelled/superseded.
pub fn run_chunked_search(
    gen: u64,
    query: string.String,
    items: Vec<model.CatalogItem>^,
    active_gen: AtomicI64^,
    shutdown_flag: AtomicI32^,
    out_chan: task.Chan<SearchUpdate>^,
    metrics: SearchMetrics^,
    chunk_size: i64,
    chunk_delay_ms: u64,
) -> bool {
    let _ = atomic_fetch_add_ordered(metrics.tasks_started^, 1i64, MemoryOrder.AcqRel)
    var aborted: bool = false
    defer {
        if aborted || is_cancelled() {
            let _ = atomic_fetch_add_ordered(metrics.tasks_cancelled^, 1i64, MemoryOrder.AcqRel)
        }
        let _ = atomic_fetch_add_ordered(metrics.tasks_finished^, 1i64, MemoryOrder.AcqRel)
    }

    let total = items.len()
    let step = if chunk_size > 0 { chunk_size } else { 500 }
    var cursor: i64 = 0

    while cursor < total {
        if should_abort(gen, active_gen, shutdown_flag) {
            aborted = true
            return false
        }

        let end = if cursor + step < total { cursor + step } else { total }
        var batch: Vec<i64> = Vec.new()
        var idx = cursor
        while idx < end {
            let item = items.at(idx)
            if matches_query(item, query^) {
                batch.push(item.id)
            }
            idx += 1
        }

        if should_abort(gen, active_gen, shutdown_flag) {
            aborted = true
            return false
        }

        let is_done = end == total
        let delivered = out_chan.send(SearchUpdate {
            gen: gen,
            scanned: end,
            total: total,
            done: is_done,
            matches: batch,
        })
        if !delivered {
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

// Synchronous helper for full-catalog initial population (empty query) or
// instant filtering in single-threaded hosts.
pub fn filter_all_sync(items: Vec<model.CatalogItem>^, query: string.String^) -> Vec<i64> {
    var out: Vec<i64> = Vec.new()
    let total = items.len()
    if string.is_empty(query) {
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
        if matches_query(item, query) {
            out.push(item.id)
        }
        i += 1
    }
    return out
}
