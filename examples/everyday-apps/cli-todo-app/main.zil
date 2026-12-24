// Everyday CLI application: persistent CLI Todo manager with atomic saves.
// Usage:
//   cli-todo-app <store_file> add <title>
//   cli-todo-app <store_file> list
//   cli-todo-app <store_file> done <id>
//   cli-todo-app <store_file> remove <id>
//   cli-todo-app <store_file> stats
import std.env;
import std.int;
import std.io;
import storage;
import commands;

fn require_arg(index: i64) -> Vec<u8>!storage.TodoError {
    env.arg(index) match {
        Option.Some(v) => { return v; },
        Option.None() => { return .err(storage.TodoError.BadArgs); }
    };
}

fn out_print(s: [u8]^) -> ()!storage.TodoError {
    io.print(s) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(storage.TodoError.Io); }
    };
}

fn out_println_i64(n: i64) -> ()!storage.TodoError {
    io.println_i64(n) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(storage.TodoError.Io); }
    };
}

fn parse_positive_id(raw: [u8]^) -> i64!storage.TodoError {
    int.parse_i64(raw) match {
        .ok(n) => {
            if n <= 0 {
                return .err(storage.TodoError.InvalidId);
            }
            return n;
        },
        .err(_) => { return .err(storage.TodoError.InvalidId); }
    };
}

fn run_cli() -> ()!storage.TodoError {
    let argc = env.arg_count();
    if argc < 3 {
        return .err(storage.TodoError.BadArgs);
    }
    let db_arg = require_arg(1)!;
    let cmd_arg = require_arg(2)!;
    let db_path = db_arg.as_slice();
    let cmd = cmd_arg.as_slice();
    let byte_limit: i64 = 16777216;

    if storage.bytes_eq(cmd, "add") {
        if argc != 4 {
            return .err(storage.TodoError.BadArgs);
        }
        let title_arg = require_arg(3)!;
        var list = storage.load(db_path, byte_limit)!;
        let id = commands.add_todo(list~, title_arg.as_slice(), byte_limit)!;
        storage.save_atomic(db_path, list^)!;
        out_print("ADDED ")!;
        out_println_i64(id)!;
        return ();
    }

    if storage.bytes_eq(cmd, "list") {
        if argc != 3 {
            return .err(storage.TodoError.BadArgs);
        }
        let list = storage.load(db_path, byte_limit)!;
        return commands.print_list(list^);
    }

    if storage.bytes_eq(cmd, "done") {
        if argc != 4 {
            return .err(storage.TodoError.BadArgs);
        }
        let id_arg = require_arg(3)!;
        let target_id = parse_positive_id(id_arg.as_slice())!;
        var list = storage.load(db_path, byte_limit)!;
        commands.mark_done(list~, target_id)!;
        storage.save_atomic(db_path, list^)!;
        out_print("DONE ")!;
        out_println_i64(target_id)!;
        return ();
    }

    if storage.bytes_eq(cmd, "remove") {
        if argc != 4 {
            return .err(storage.TodoError.BadArgs);
        }
        let id_arg = require_arg(3)!;
        let target_id = parse_positive_id(id_arg.as_slice())!;
        var list = storage.load(db_path, byte_limit)!;
        commands.remove_todo(list~, target_id)!;
        storage.save_atomic(db_path, list^)!;
        out_print("REMOVED ")!;
        out_println_i64(target_id)!;
        return ();
    }

    if storage.bytes_eq(cmd, "stats") {
        if argc != 3 {
            return .err(storage.TodoError.BadArgs);
        }
        let list = storage.load(db_path, byte_limit)!;
        return commands.print_stats(list^);
    }

    return .err(storage.TodoError.BadArgs);
}

fn main() -> i32 {
    run_cli() match {
        .ok(_) => { return 0; },
        .err(e) => {
            e match {
                storage.TodoError.BadArgs() => {
                    let _ = io.eprintln("usage: cli-todo-app <store_file> <add|list|done|remove|stats> [arg]");
                    return 2;
                },
                storage.TodoError.InvalidId() => {
                    let _ = io.eprintln("error: todo ID must be a positive integer");
                    return 2;
                },
                storage.TodoError.EmptyTitle() => {
                    let _ = io.eprintln("error: todo title must not be empty");
                    return 2;
                },
                storage.TodoError.NotFound() => {
                    let _ = io.eprintln("error: todo ID not found");
                    return 1;
                },
                storage.TodoError.CorruptStore() => {
                    let _ = io.eprintln("error: corrupt todo store file");
                    return 1;
                },
                storage.TodoError.InvalidUtf8() => {
                    let _ = io.eprintln("error: invalid UTF-8 input");
                    return 1;
                },
                storage.TodoError.Allocation() => {
                    let _ = io.eprintln("error: allocation failed");
                    return 1;
                },
                storage.TodoError.Io() => {
                    let _ = io.eprintln("error: filesystem I/O failure");
                    return 1;
                },
            }
        }
    };
}
