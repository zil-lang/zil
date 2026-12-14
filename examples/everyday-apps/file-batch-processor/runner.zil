// Concurrent multi-worker directory batch runner with atomic temp-file writes.
import std.fs
import std.int
import std.io
import std.path
import transform

pub enum BatchError {
    MissingInputDir,
    InvalidOutputDir,
    ReadDirFailed,
    ProcessFailed,
    WriteFailed,
    ThreadFailed,
    Allocation
}

pub struct FileReport {
    name: Vec<u8>;
    pub stats: transform.FileStats
}

struct SharedBatch {
    input_dir: Vec<u8>;
    output_dir: Vec<u8>;
    files: Vec<Vec<u8>>;
    pub next_index: i64;
    reports: Vec<FileReport>;
    pub failed_code: i32
}

struct WorkItem {
    pub has_work: bool;
    input_dir: Vec<u8>;
    output_dir: Vec<u8>;
    file_name: Vec<u8>
}

fn push_byte_vec(buf: Vec<u8>~, b: u8) -> void!BatchError {
    let cur = buf.len()
    if cur >= buf.capacity() {
        var next: i64 = 16
        if cur >= 16 { next = cur * 2 }
        if !buf.reserve(next) { return BatchError.Allocation }
    }
    match buf.try_push(b) {
        .ok(()) => { return () },
        .err(_) => { return BatchError.Allocation }
    }
}

fn push_bytes_vec(items: Vec<Vec<u8>>~, item: Vec<u8>) -> void!BatchError {
    let cur = items.len()
    if cur >= items.capacity() {
        var next: i64 = 8
        if cur >= 8 { next = cur * 2 }
        if !items.reserve(next) { return BatchError.Allocation }
    }
    match items.try_push(item) {
        .ok(()) => { return () },
        .err(_) => { return BatchError.Allocation }
    }
}

fn push_report_vec(items: Vec<FileReport>~, item: FileReport) -> void!BatchError {
    let cur = items.len()
    if cur >= items.capacity() {
        var next: i64 = 8
        if cur >= 8 { next = cur * 2 }
        if !items.reserve(next) { return BatchError.Allocation }
    }
    match items.try_push(item) {
        .ok(()) => { return () },
        .err(_) => { return BatchError.Allocation }
    }
}

fn push_i64_vec(items: Vec<i64>~, item: i64) -> void!BatchError {
    let cur = items.len()
    if cur >= items.capacity() {
        var next: i64 = 8
        if cur >= 8 { next = cur * 2 }
        if !items.reserve(next) { return BatchError.Allocation }
    }
    match items.try_push(item) {
        .ok(()) => { return () },
        .err(_) => { return BatchError.Allocation }
    }
}

fn copy_bytes(src: [u8]^) -> Vec<u8>!BatchError {
    var out: Vec<u8> = Vec.new()
    if !out.reserve(src.len()) { return BatchError.Allocation }
    var i: i64 = 0
    while i < src.len() {
        push_byte_vec(out~, src[i])!
        i += 1
    }
    return out
}

fn make_temp_name(file_name: [u8]^) -> Vec<u8>!BatchError {
    let suffix = ".tmp"
    var out: Vec<u8> = Vec.new()
    if !out.reserve(1 + file_name.len() + suffix.len()) {
        return BatchError.Allocation
    }
    push_byte_vec(out~, 46u8)!
    var i: i64 = 0
    while i < file_name.len() {
        push_byte_vec(out~, file_name[i])!
        i += 1
    }
    var j: i64 = 0
    while j < suffix.len() {
        push_byte_vec(out~, suffix[j])!
        j += 1
    }
    return out
}

fn process_single_file(
    input_dir: [u8]^,
    output_dir: [u8]^,
    file_name: [u8]^
) -> transform.FileStats!BatchError {
    var in_path: Vec<u8> = Vec.new()
    match path.join(input_dir, file_name) {
        .err(_) => { return BatchError.ProcessFailed },
        .ok(p) => { in_path = p }
    }
    var out_path: Vec<u8> = Vec.new()
    match path.join(output_dir, file_name) {
        .err(_) => { return BatchError.WriteFailed },
        .ok(p) => { out_path = p }
    }
    let tmp_name = make_temp_name(file_name)!
    var tmp_path: Vec<u8> = Vec.new()
    match path.join(output_dir, tmp_name.as_slice()) {
        .err(_) => { return BatchError.WriteFailed },
        .ok(p) => { tmp_path = p }
    }

    var raw: Vec<u8> = Vec.new()
    match fs.read_to_bytes(in_path.as_slice()) {
        .err(_) => { return BatchError.ProcessFailed },
        .ok(b) => { raw = b }
    }

    match transform.process_text(raw.as_slice()) {
        .err(_) => { return BatchError.ProcessFailed },
        .ok(transformed) => {
            match fs.write_bytes(tmp_path.as_slice(), transform.content_bytes(transformed^)) {
                .err(_) => {
                    match fs.remove_file(tmp_path.as_slice()) {
                        .ok(_) => {},
                        .err(_) => {}
                    }
                    return BatchError.WriteFailed
                },
                .ok(_) => {}
            }
            match fs.rename(tmp_path.as_slice(), out_path.as_slice()) {
                .err(_) => {
                    match fs.remove_file(tmp_path.as_slice()) {
                        .ok(_) => {},
                        .err(_) => {}
                    }
                    return BatchError.WriteFailed
                },
                .ok(_) => {}
            }
            return transformed.stats
        }
    }
}

fn copy_file_name_at(files: Vec<Vec<u8>>^, idx: i64) -> Vec<u8>!BatchError {
    let name_ref = files.at(idx)
    return copy_bytes(name_ref.as_slice())
}

fn take_next_work(cell: Mutex<SharedBatch>) -> WorkItem {
    return mutex_with(cell, (state: SharedBatch~) -> WorkItem => {
        if state.failed_code != 0 || state.next_index >= state.files.len() {
            return WorkItem {
                has_work: false,
                input_dir: Vec.new(),
                output_dir: Vec.new(),
                file_name: Vec.new()
            }
        }
        let idx = state.next_index
        state.next_index = idx + 1
        match copy_bytes(state.input_dir.as_slice()) {
            .err(_) => {
                state.failed_code = 3
                return WorkItem {
                    has_work: false,
                    input_dir: Vec.new(),
                    output_dir: Vec.new(),
                    file_name: Vec.new()
                }
            },
            .ok(in_copy) => {
                match copy_bytes(state.output_dir.as_slice()) {
                    .err(_) => {
                        state.failed_code = 3
                        return WorkItem {
                            has_work: false,
                            input_dir: Vec.new(),
                            output_dir: Vec.new(),
                            file_name: Vec.new()
                        }
                    },
                    .ok(out_copy) => {
                        match copy_file_name_at(state.files^, idx) {
                            .err(_) => {
                                state.failed_code = 3
                                return WorkItem {
                                    has_work: false,
                                    input_dir: Vec.new(),
                                    output_dir: Vec.new(),
                                    file_name: Vec.new()
                                }
                            },
                            .ok(name_copy) => {
                                return WorkItem {
                                    has_work: true,
                                    input_dir: in_copy,
                                    output_dir: out_copy,
                                    file_name: name_copy
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

fn push_report_locked(state: SharedBatch~, report: FileReport) -> i32 {
    match push_report_vec(state.reports~, report) {
        .err(_) => {
            state.failed_code = 3
            return 3
        },
        .ok(_) => { return 0 }
    }
}

fn record_report(cell: Mutex<SharedBatch>, report: FileReport) -> i32 {
    var guard = mutex_lock(cell)
    let state = mutex_value(guard~)
    let rc = push_report_locked(state, report)
    mutex_unlock(guard)
    return rc
}

fn worker(cell: Mutex<SharedBatch>) -> i32 {
    loop {
        let item = take_next_work(cell)
        if !item.has_work {
            break
        }
        match process_single_file(
            item.input_dir.as_slice(),
            item.output_dir.as_slice(),
            item.file_name.as_slice()
        ) {
            .err(err_kind) => {
                var code: i32 = 1
                match err_kind {
                    BatchError.WriteFailed() => { code = 2 },
                    _ => { code = 1 }
                }
                let ignored = mutex_with(cell, (state: SharedBatch~) -> i32 => {
                    if state.failed_code == 0 {
                        state.failed_code = code
                    }
                    return 0
                })
                if ignored != 0 { return 1 }
                return code
            },
            .ok(stats) => {
                match copy_bytes(item.file_name.as_slice()) {
                    .err(_) => { return 3 },
                    .ok(name_copy) => {
                        let report = FileReport {
                            name: name_copy,
                            stats: stats
                        }
                        let rc = record_report(cell, report)
                        if rc != 0 { return rc }
                    }
                }
            }
        }
    }
    return 0
}

fn print_u64(val: u64) -> void!io.Error {
    let dec = int.format_u64(val)
    return io.print(dec.bytes[0..dec.len]^)
}

fn print_sorted_reports(reports: Vec<FileReport>^) -> void!BatchError {
    let count = reports.len()
    var order: Vec<i64> = Vec.new()
    var i: i64 = 0
    while i < count {
        push_i64_vec(order~, i)!
        i += 1
    }

    // Insertion sort indices by filename for deterministic output across threads.
    var a: i64 = 1
    while a < count {
        let key_idx = order.at(a).*
        var b = a - 1
        while b >= 0 {
            let cur_idx = order.at(b).*
            let cmp = transform.bytes_cmp(
                reports.at(cur_idx).name.as_slice(),
                reports.at(key_idx).name.as_slice()
            )
            if cmp > 0 {
                let dst = order.at_mut(b + 1)
                dst.* = cur_idx
                b -= 1
            } else {
                break
            }
        }
        let place = order.at_mut(b + 1)
        place.* = key_idx
        a += 1
    }

    var total_lines: i64 = 0
    var total_words: i64 = 0
    var total_redacted: i64 = 0
    var total_bytes: i64 = 0
    var pos: i64 = 0
    while pos < count {
        let idx = order.at(pos).*
        let rep = reports.at(idx)
        total_lines += rep.stats.lines
        total_words += rep.stats.words
        total_redacted += rep.stats.redacted
        total_bytes += rep.stats.output_bytes

        match io.print("FILE ") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(rep.name.as_slice()) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(" lines=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print_i64(rep.stats.lines) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(" words=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print_i64(rep.stats.words) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(" redacted=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print_i64(rep.stats.redacted) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(" bytes=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print_i64(rep.stats.output_bytes) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.print(" checksum=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match print_u64(rep.stats.checksum) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        match io.println("") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
        pos += 1
    }

    match io.print("TOTAL files=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print_i64(count) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print(" lines=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print_i64(total_lines) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print(" words=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print_i64(total_words) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print(" redacted=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print_i64(total_redacted) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.print(" bytes=") { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    match io.println_i64(total_bytes) { .ok(_) => {}, .err(_) => { return BatchError.WriteFailed } }
    return ()
}

fn is_target_in_dir(input_dir: [u8]^, name: [u8]^) -> bool!BatchError {
    if !transform.is_target_file(name) {
        return false
    }
    match path.join(input_dir, name) {
        .err(_) => { return BatchError.ReadDirFailed },
        .ok(full_path) => { return fs.is_file(full_path.as_slice()) }
    }
}

pub fn run_batch(input_dir: [u8]^, output_dir: [u8]^) -> void!BatchError {
    if !fs.is_dir(input_dir) {
        return BatchError.MissingInputDir
    }
    match fs.mkdir_all(output_dir) {
        .err(_) => { return BatchError.InvalidOutputDir },
        .ok(_) => {}
    }

    var targets: Vec<Vec<u8>> = Vec.new()
    match fs.read_dir(input_dir) {
        .err(_) => { return BatchError.ReadDirFailed },
        .ok(raw_entries) => {
            var idx: i64 = 0
            while idx < raw_entries.len() {
                let entry_ref = raw_entries.at(idx)
                let keep = is_target_in_dir(input_dir, entry_ref.as_slice())!
                if keep {
                    let copied = copy_bytes(entry_ref.as_slice())!
                    push_bytes_vec(targets~, copied)!
                }
                idx += 1
            }
        }
    }

    let in_copy = copy_bytes(input_dir)!
    let out_copy = copy_bytes(output_dir)!
    let reports: Vec<FileReport> = Vec.new()
    match mutex_create(SharedBatch {
        input_dir: in_copy,
        output_dir: out_copy,
        files: targets,
        next_index: 0,
        reports: reports,
        failed_code: 0
    }) {
        .err(_) => { return BatchError.Allocation },
        .ok(cell) => {
            let (created, child_rc, parent_rc) = thread_scope(
                worker,
                cell,
                () -> i32 => worker(cell)
            )
            if !created { return BatchError.ThreadFailed }
            if child_rc != 0 || parent_rc != 0 {
                if child_rc == 2 || parent_rc == 2 { return BatchError.WriteFailed }
                return BatchError.ProcessFailed
            }

            let failed = mutex_with(cell, (state: SharedBatch~) -> i32 => {
                return state.failed_code
            })
            if failed != 0 {
                if failed == 2 { return BatchError.WriteFailed }
                return BatchError.ProcessFailed
            }

            var guard = mutex_lock(cell)
            let state = mutex_value(guard~)
            let res = print_sorted_reports(state.reports^)
            mutex_unlock(guard)
            return res
        }
    }
}
