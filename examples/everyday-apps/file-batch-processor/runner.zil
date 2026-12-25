// Concurrent multi-worker directory batch runner with atomic temp-file writes.
import std.fs;
import std.int;
import std.io;
import std.path;
import transform;

pub enum BatchError {
    MissingInputDir,
    InvalidOutputDir,
    ReadDirFailed,
    ProcessFailed,
    WriteFailed,
    ThreadFailed,
    Allocation,
}

pub struct FileReport {
    name: Vec<u8>,
    pub stats: transform.FileStats,
}

struct SharedBatch {
    input_dir: Vec<u8>,
    output_dir: Vec<u8>,
    files: Vec<Vec<u8>>,
    pub next_index: i64,
    reports: Vec<FileReport>,
    pub failed_code: i32,
}

struct WorkItem {
    pub has_work: bool,
    input_dir: Vec<u8>,
    output_dir: Vec<u8>,
    file_name: Vec<u8>,
}

fn push_byte_vec(buf: Vec<u8>~, b: u8) -> ()!BatchError {
    let cur = buf.len();
    if cur >= buf.capacity() {
        var next: i64 = 16;
        if cur >= 16 { next = cur * 2; }
        if !buf.reserve(next) { return .err(BatchError.Allocation); }
    }
    buf.try_push(b) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(BatchError.Allocation); }
    };
}

fn push_bytes_vec(items: Vec<Vec<u8>>~, item: Vec<u8>) -> ()!BatchError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 { next = cur * 2; }
        if !items.reserve(next) { return .err(BatchError.Allocation); }
    }
    items.try_push(item) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(BatchError.Allocation); }
    };
}

fn push_report_vec(items: Vec<FileReport>~, item: FileReport) -> ()!BatchError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 { next = cur * 2; }
        if !items.reserve(next) { return .err(BatchError.Allocation); }
    }
    items.try_push(item) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(BatchError.Allocation); }
    };
}

fn push_i64_vec(items: Vec<i64>~, item: i64) -> ()!BatchError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 { next = cur * 2; }
        if !items.reserve(next) { return .err(BatchError.Allocation); }
    }
    items.try_push(item) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(BatchError.Allocation); }
    };
}

fn copy_bytes(src: [u8]^) -> Vec<u8>!BatchError {
    var out: Vec<u8> = Vec.new();
    if !out.reserve(src.len()) { return .err(BatchError.Allocation); }
    var i: i64 = 0;
    while i < src.len() {
        push_byte_vec(out~, src[i])!;
        i += 1;
    }
    return out;
}

fn make_temp_name(file_name: [u8]^) -> Vec<u8>!BatchError {
    let suffix = ".tmp";
    var out: Vec<u8> = Vec.new();
    if !out.reserve(1 + file_name.len() + suffix.len()) {
        return .err(BatchError.Allocation);
    }
    push_byte_vec(out~, 46u8)!;
    var i: i64 = 0;
    while i < file_name.len() {
        push_byte_vec(out~, file_name[i])!;
        i += 1;
    }
    var j: i64 = 0;
    while j < suffix.len() {
        push_byte_vec(out~, suffix[j])!;
        j += 1;
    }
    return out;
}

fn process_single_file(
    input_dir: [u8]^,
    output_dir: [u8]^,
    file_name: [u8]^
) -> transform.FileStats!BatchError {
    var in_path: Vec<u8> = Vec.new();
    path.join(input_dir, file_name) match {
        .err(_) => { return .err(BatchError.ProcessFailed); },
        .ok(p) => { in_path = p; }
    };
    var out_path: Vec<u8> = Vec.new();
    path.join(output_dir, file_name) match {
        .err(_) => { return .err(BatchError.WriteFailed); },
        .ok(p) => { out_path = p; }
    };
    let tmp_name = make_temp_name(file_name)!;
    var tmp_path: Vec<u8> = Vec.new();
    path.join(output_dir, tmp_name.as_slice()) match {
        .err(_) => { return .err(BatchError.WriteFailed); },
        .ok(p) => { tmp_path = p; }
    };

    var raw: Vec<u8> = Vec.new();
    fs.read_to_bytes(in_path.as_slice()) match {
        .err(_) => { return .err(BatchError.ProcessFailed); },
        .ok(b) => { raw = b; }
    };

    transform.process_text(raw.as_slice()) match {
        .err(_) => { return .err(BatchError.ProcessFailed); },
        .ok(transformed) => {
            fs.write_bytes(tmp_path.as_slice(), transform.content_bytes(transformed^)) match {
                .err(_) => {
                    fs.remove_file(tmp_path.as_slice()) match {
                        .ok(_) => {},
                        .err(_) => {}
                    };
                    return .err(BatchError.WriteFailed);
                },
                .ok(_) => {}
            };
            fs.rename(tmp_path.as_slice(), out_path.as_slice()) match {
                .err(_) => {
                    fs.remove_file(tmp_path.as_slice()) match {
                        .ok(_) => {},
                        .err(_) => {}
                    };
                    return .err(BatchError.WriteFailed);
                },
                .ok(_) => {}
            };
            return transformed.stats;
        }
    };
}

fn copy_file_name_at(files: Vec<Vec<u8>>^, idx: i64) -> Vec<u8>!BatchError {
    let name_ref = files.at(idx);
    return copy_bytes(name_ref.as_slice());
}

fn take_next_work(cell: Mutex<SharedBatch>^) -> WorkItem {
    return mutex_with(cell, (state: SharedBatch~) -> WorkItem => {
        if state.failed_code != 0 || state.next_index >= state.files.len() {
            return WorkItem {
                has_work: false,
                input_dir: Vec.new(),
                output_dir: Vec.new(),
                file_name: Vec.new()
            };
        }
        let idx = state.next_index;
        state.next_index = idx + 1;
        copy_bytes(state.input_dir.as_slice()) match {
            .err(_) => {
                state.failed_code = 3;
                return WorkItem {
                    has_work: false,
                    input_dir: Vec.new(),
                    output_dir: Vec.new(),
                    file_name: Vec.new()
                };
            },
            .ok(in_copy) => {
                copy_bytes(state.output_dir.as_slice()) match {
                    .err(_) => {
                        state.failed_code = 3;
                        return WorkItem {
                            has_work: false,
                            input_dir: Vec.new(),
                            output_dir: Vec.new(),
                            file_name: Vec.new()
                        };
                    },
                    .ok(out_copy) => {
                        copy_file_name_at(state.files^, idx) match {
                            .err(_) => {
                                state.failed_code = 3;
                                return WorkItem {
                                    has_work: false,
                                    input_dir: Vec.new(),
                                    output_dir: Vec.new(),
                                    file_name: Vec.new()
                                };
                            },
                            .ok(name_copy) => {
                                return WorkItem {
                                    has_work: true,
                                    input_dir: in_copy,
                                    output_dir: out_copy,
                                    file_name: name_copy
                                };
                            }
                        }
                    }
                }
            }
        }
    });
}

fn push_report_locked(state: SharedBatch~, report: FileReport) -> i32 {
    push_report_vec(state.reports~, report) match {
        .err(_) => {
            state.failed_code = 3;
            return 3;
        },
        .ok(_) => { return 0; }
    };
}

fn record_report(cell: Mutex<SharedBatch>^, report: FileReport) -> i32 {
    var guard = mutex_lock(cell);
    let state = mutex_value(guard~);
    let rc = push_report_locked(state, report);
    mutex_unlock(guard);
    return rc;
}

fn worker(cell: Mutex<SharedBatch>^) -> i32 {
    loop {
        let item = take_next_work(cell);
        if !item.has_work {
            break;
        }
        process_single_file(
            item.input_dir.as_slice(),
            item.output_dir.as_slice(),
            item.file_name.as_slice()
        ) match {
            .err(err_kind) => {
                var code: i32 = 1;
                err_kind match {
                    BatchError.WriteFailed() => { code = 2; },
                    _ => { code = 1; }
                };
                let ignored = mutex_with(cell, (state: SharedBatch~) -> i32 => {
                    if state.failed_code == 0 {
                        state.failed_code = code;
                    }
                    return 0;
                });
                if ignored != 0 { return 1; }
                return code;
            },
            .ok(stats) => {
                copy_bytes(item.file_name.as_slice()) match {
                    .err(_) => { return 3; },
                    .ok(name_copy) => {
                        let report = FileReport {
                            name: name_copy,
                            stats: stats
                        };
                        let rc = record_report(cell, report);
                        if rc != 0 { return rc; }
                    }
                }
            }
        };
    }
    return 0;
}

fn print_u64(val: u64) -> ()!io.Error {
    let dec = int.format_u64(val);
    return io.print(dec.bytes[0..dec.len]^);
}

fn print_sorted_reports(reports: Vec<FileReport>^) -> ()!BatchError {
    let count = reports.len();
    var order: Vec<i64> = Vec.new();
    var i: i64 = 0;
    while i < count {
        push_i64_vec(order~, i)!;
        i += 1;
    }

    // Insertion sort indices by filename for deterministic output across threads.
    var a: i64 = 1;
    while a < count {
        let key_idx = order.at(a).*;
        var b = a - 1;
        while b >= 0 {
            let cur_idx = order.at(b).*;
            let cmp = transform.bytes_cmp(
                reports.at(cur_idx).name.as_slice(),
                reports.at(key_idx).name.as_slice()
            );
            if cmp > 0 {
                let dst = order.at_mut(b + 1);
                dst.* = cur_idx;
                b -= 1;
            } else {
                break;
            }
        }
        let place = order.at_mut(b + 1);
        place.* = key_idx;
        a += 1;
    }

    var total_lines: i64 = 0;
    var total_words: i64 = 0;
    var total_redacted: i64 = 0;
    var total_bytes: i64 = 0;
    var pos: i64 = 0;
    while pos < count {
        let idx = order.at(pos).*;
        let rep = reports.at(idx);
        total_lines += rep.stats.lines;
        total_words += rep.stats.words;
        total_redacted += rep.stats.redacted;
        total_bytes += rep.stats.output_bytes;

        io.print("FILE ") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(rep.name.as_slice()) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(" lines=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print_i64(rep.stats.lines) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(" words=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print_i64(rep.stats.words) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(" redacted=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print_i64(rep.stats.redacted) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(" bytes=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print_i64(rep.stats.output_bytes) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.print(" checksum=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        print_u64(rep.stats.checksum) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        io.println("") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
        pos += 1;
    }

    io.print("TOTAL files=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print_i64(count) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print(" lines=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print_i64(total_lines) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print(" words=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print_i64(total_words) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print(" redacted=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print_i64(total_redacted) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.print(" bytes=") match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    io.println_i64(total_bytes) match { .ok(_) => {}, .err(_) => { return .err(BatchError.WriteFailed); } };
    return ();
}

fn is_target_in_dir(input_dir: [u8]^, name: [u8]^) -> bool!BatchError {
    if !transform.is_target_file(name) {
        return false;
    }
    path.join(input_dir, name) match {
        .err(_) => { return .err(BatchError.ReadDirFailed); },
        .ok(full_path) => { return fs.is_file(full_path.as_slice()); }
    };
}

pub fn run_batch(input_dir: [u8]^, output_dir: [u8]^) -> ()!BatchError {
    if !fs.is_dir(input_dir) {
        return .err(BatchError.MissingInputDir);
    }
    fs.mkdir_all(output_dir) match {
        .err(_) => { return .err(BatchError.InvalidOutputDir); },
        .ok(_) => {}
    };

    var targets: Vec<Vec<u8>> = Vec.new();
    fs.read_dir(input_dir) match {
        .err(_) => { return .err(BatchError.ReadDirFailed); },
        .ok(raw_entries) => {
            var idx: i64 = 0;
            while idx < raw_entries.len() {
                let entry_ref = raw_entries.at(idx);
                let keep = is_target_in_dir(input_dir, entry_ref.as_slice())!;
                if keep {
                    let copied = copy_bytes(entry_ref.as_slice())!;
                    push_bytes_vec(targets~, copied)!;
                }
                idx += 1;
            }
        }
    };

    let in_copy = copy_bytes(input_dir)!;
    let out_copy = copy_bytes(output_dir)!;
    let reports: Vec<FileReport> = Vec.new();
    mutex_create(SharedBatch {
        input_dir: in_copy,
        output_dir: out_copy,
        files: targets,
        next_index: 0,
        reports: reports,
        failed_code: 0
    }) match {
        .err(_) => { return .err(BatchError.Allocation); },
        .ok(cell) => {
            let child = go worker(cell^);
            let parent_rc = worker(cell^);
            let child_rc = child.wait();
            if child_rc != 0 || parent_rc != 0 {
                if child_rc == 2 || parent_rc == 2 { return .err(BatchError.WriteFailed); }
                return .err(BatchError.ProcessFailed);
            }

            let failed = mutex_with(cell^, (state: SharedBatch~) -> i32 => {
                return state.failed_code;
            });
            if failed != 0 {
                if failed == 2 { return .err(BatchError.WriteFailed); }
                return .err(BatchError.ProcessFailed);
            }

            var guard = mutex_lock(cell^);
            let state = mutex_value(guard~);
            let res = print_sorted_reports(state.reports^);
            mutex_unlock(guard);
            return res;
        }
    };
}
