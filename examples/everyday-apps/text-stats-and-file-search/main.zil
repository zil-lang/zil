// Everyday CLI application: recursive text statistics and file search.
// Usage:
//   text-stats-and-file-search stats <path>
//   text-stats-and-file-search search <path> <query>
//   text-stats-and-file-search summary <path> <query>
import std.env;
import std.fs;
import std.io;
import std.path;
import std.string;
import stats;
import search;

enum AppError {
    BadArgs,
    MissingPath,
    EmptyQuery,
    InvalidUtf8,
    Allocation,
    Io,
}

fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
    if a.len() != b.len() {
        return false;
    }
    var at: i64 = 0;
    while at < a.len() {
        if a[at] != b[at] {
            return false;
        }
        at += 1;
    }
    return true;
}

fn bytes_less(a: [u8]^, b: [u8]^) -> bool {
    var at: i64 = 0;
    while at < a.len() && at < b.len() {
        if a[at] < b[at] {
            return true;
        }
        if a[at] > b[at] {
            return false;
        }
        at += 1;
    }
    return a.len() < b.len();
}

fn out_print(s: [u8]^) -> ()!AppError {
    io.print(s) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(AppError.Io); }
    };
}

fn out_print_i64(n: i64) -> ()!AppError {
    io.print_i64(n) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(AppError.Io); }
    };
}

fn out_println_i64(n: i64) -> ()!AppError {
    io.println_i64(n) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(AppError.Io); }
    };
}

fn require_arg(index: i64) -> Vec<u8>!AppError {
    env.arg(index) match {
        Option.Some(v) => { return v; },
        Option.None() => { return .err(AppError.BadArgs); }
    };
}

fn sort_names(input: Vec<Vec<u8>>) -> Vec<Vec<u8>>!AppError {
    var names = input;
    var sorted: Vec<Vec<u8>> = Vec.new();
    let total = names.len();
    if total > 0 {
        if !sorted.reserve(total) {
            return .err(AppError.Allocation);
        }
    }
    while names.len() > 0 {
        var best: i64 = 0;
        var idx: i64 = 1;
        let remaining = names.len();
        while idx < remaining {
            let candidate = names.at(idx);
            let current = names.at(best);
            if bytes_less(candidate.as_slice(), current.as_slice()) {
                best = idx;
            }
            idx += 1;
        }
        var rest: Vec<Vec<u8>> = Vec.new();
        var pops = remaining - 1 - best;
        while pops > 0 {
            names.pop() match {
                Option.Some(v) => { rest.push(v) },
                Option.None() => { return .err(AppError.Allocation); }
            };
            pops -= 1;
        }
        names.pop() match {
            Option.Some(chosen) => {
                sorted.try_push(chosen) match {
                    .ok(_) => {},
                    .err(_) => { return .err(AppError.Allocation); }
                }
            },
            Option.None() => { return .err(AppError.Allocation); }
        };
        while rest.len() > 0 {
            rest.pop() match {
                Option.Some(v) => { names.push(v) },
                Option.None() => { return .err(AppError.Allocation); }
            };
        }
    }
    return sorted;
}

fn read_file_bytes(full_path: [u8]^) -> Vec<u8>!AppError {
    fs.read_to_bytes(full_path) match {
        .ok(b) => { return b; },
        .err(_) => { return .err(AppError.Io); }
    };
}

fn read_dir_entries(full_path: [u8]^) -> Vec<Vec<u8>>!AppError {
    fs.read_dir(full_path) match {
        .ok(items) => { return items; },
        .err(_) => { return .err(AppError.Io); }
    };
}

fn join_paths(base: [u8]^, child: [u8]^) -> Vec<u8>!AppError {
    path.join(base, child) match {
        .ok(p) => { return p; },
        .err(_) => { return .err(AppError.Allocation); }
    };
}

fn decode_utf8(raw: [u8]^, byte_limit: i64) -> string.String!AppError {
    string.from_utf8(raw, byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(AppError.InvalidUtf8); }
    };
}

fn compute_stats(content: string.String^, byte_limit: i64) -> stats.FileStats!AppError {
    stats.count_text(content, byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(AppError.InvalidUtf8); }
    };
}

fn run_search(
    display_path: [u8]^,
    content: string.String^,
    query: [u8]^,
    byte_limit: i64,
) -> i64!AppError {
    search.search_content(display_path, content, query, byte_limit) match {
        .ok(n) => { return n; },
        .err(e) => {
            e match {
                search.SearchError.InvalidQuery() => { return .err(AppError.EmptyQuery); },
                search.SearchError.InvalidUtf8() => { return .err(AppError.InvalidUtf8); },
                search.SearchError.Capacity() => { return .err(AppError.Allocation); },
                search.SearchError.Io() => { return .err(AppError.Io); },
            }
        }
    };
}

fn print_file_stats(display_path: [u8]^, one: stats.FileStats) -> ()!AppError {
    out_print("FILE ")!;
    out_print(display_path)!;
    out_print(" lines=")!;
    out_print_i64(one.lines)!;
    out_print(" words=")!;
    out_print_i64(one.words)!;
    out_print(" bytes=")!;
    out_println_i64(one.bytes)!;
    return ();
}

fn process_file(
    full_path: [u8]^,
    display_path: [u8]^,
    do_stats: bool,
    do_search: bool,
    query: [u8]^,
    totals: stats.TotalStats~,
    total_matches: i64~,
) -> ()!AppError {
    let raw = read_file_bytes(full_path)!;
    let byte_limit: i64 = 16777216;
    let content = decode_utf8(raw.as_slice(), byte_limit)!;
    if do_stats {
        let one = compute_stats(content^, byte_limit)!;
        stats.add_file_stats(totals, one);
        print_file_stats(display_path, one)!;
    }
    if do_search {
        let matched = run_search(display_path, content^, query, byte_limit)!;
        total_matches.* += matched;
    }
    return ();
}

fn walk_path(
    full_path: [u8]^,
    display_path: [u8]^,
    do_stats: bool,
    do_search: bool,
    query: [u8]^,
    totals: stats.TotalStats~,
    total_matches: i64~,
    depth: i64,
) -> ()!AppError {
    if depth > 32 {
        return .err(AppError.Io);
    }
    if fs.is_file(full_path) {
        return process_file(
            full_path,
            display_path,
            do_stats,
            do_search,
            query,
            totals,
            total_matches,
        );
    }
    if !fs.is_dir(full_path) {
        return .err(AppError.MissingPath);
    }
    let raw_entries = read_dir_entries(full_path)!;
    let entries = sort_names(raw_entries)!;
    var idx: i64 = 0;
    let count = entries.len();
    while idx < count {
        let name = entries.at(idx);
        let child_full = join_paths(full_path, name.as_slice())!;
        let child_display = join_paths(display_path, name.as_slice())!;
        walk_path(
            child_full.as_slice(),
            child_display.as_slice(),
            do_stats,
            do_search,
            query,
            totals,
            total_matches,
            depth + 1,
        )!;
        idx += 1;
    }
    return ();
}

fn run_cli() -> ()!AppError {
    let argc = env.arg_count();
    if argc < 3 {
        return .err(AppError.BadArgs);
    }
    let mode_arg = require_arg(1)!;
    let target_arg = require_arg(2)!;
    let mode = mode_arg.as_slice();
    let target = target_arg.as_slice();

    let is_stats = bytes_eq(mode, "stats");
    let is_search = bytes_eq(mode, "search");
    let is_summary = bytes_eq(mode, "summary");
    if !is_stats && !is_search && !is_summary {
        return .err(AppError.BadArgs);
    }

    if is_stats {
        if argc != 3 {
            return .err(AppError.BadArgs);
        }
        if !fs.exists(target) {
            return .err(AppError.MissingPath);
        }
        var totals = stats.empty_totals();
        var matches: i64 = 0;
        var root_label: [u8]^ = path.file_name(target);
        if fs.is_dir(target) {
            root_label = "";
        }
        walk_path(target, root_label, true, false, "", totals~, matches~, 0)!;
        out_print("TOTAL files=")!;
        out_print_i64(totals.files)!;
        out_print(" lines=")!;
        out_print_i64(totals.lines)!;
        out_print(" words=")!;
        out_print_i64(totals.words)!;
        out_print(" bytes=")!;
        out_println_i64(totals.bytes)!;
        return ();
    }

    if argc != 4 {
        return .err(AppError.BadArgs);
    }
    let query_arg = require_arg(3)!;
    let query = query_arg.as_slice();
    if query.len() == 0 {
        return .err(AppError.EmptyQuery);
    }
    if !fs.exists(target) {
        return .err(AppError.MissingPath);
    }

    var totals = stats.empty_totals();
    var matches: i64 = 0;
    var root_label: [u8]^ = path.file_name(target);
    if fs.is_dir(target) {
        root_label = "";
    }
    walk_path(target, root_label, is_summary, true, query, totals~, matches~, 0)!;

    if is_summary {
        out_print("TOTAL files=")!;
        out_print_i64(totals.files)!;
        out_print(" lines=")!;
        out_print_i64(totals.lines)!;
        out_print(" words=")!;
        out_print_i64(totals.words)!;
        out_print(" bytes=")!;
        out_print_i64(totals.bytes)!;
        out_print(" matches=")!;
        out_println_i64(matches)!;
    } else {
        out_print("TOTAL_MATCHES ")!;
        out_println_i64(matches)!;
    }
    return ();
}

fn main() -> i32 {
    run_cli() match {
        .ok(_) => { return 0; },
        .err(e) => {
            e match {
                AppError.BadArgs() => {
                    let _ = io.eprintln("usage: text-stats-and-file-search <stats|search|summary> <path> [query]");
                    return 2;
                },
                AppError.EmptyQuery() => {
                    let _ = io.eprintln("error: search query must not be empty");
                    return 2;
                },
                AppError.MissingPath() => {
                    let _ = io.eprintln("error: path does not exist");
                    return 1;
                },
                AppError.InvalidUtf8() => {
                    let _ = io.eprintln("error: invalid UTF-8 input");
                    return 1;
                },
                AppError.Allocation() => {
                    let _ = io.eprintln("error: allocation failed");
                    return 1;
                },
                AppError.Io() => {
                    let _ = io.eprintln("error: filesystem I/O failure");
                    return 1;
                },
            }
        }
    };
}
