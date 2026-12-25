// Everyday CLI application: JSON validation, path querying, and deterministic round-trip serialization.
// Usage:
//   json-processor validate <file.json>
//   json-processor format <file.json> [out.json]
//   json-processor query <file.json> <path>
import std.env;
import std.fs;
import std.io;
import lexer;
import value;

enum CliError {
    BadArgs,
    Json(lexer.JsonError),
}

fn require_arg(index: i64) -> Vec<u8>!CliError {
    env.arg(index) match {
        Option.Some(v) => { return v; },
        Option.None() => { return .err(CliError.BadArgs); }
    };
}

fn read_json_bytes(path: [u8]^) -> Vec<u8>!lexer.JsonError {
    fs.read_to_bytes(path) match {
        .ok(b) => { return b; },
        .err(_) => { return .err(lexer.JsonError.Io); }
    };
}

fn write_json_bytes(path: [u8]^, data: [u8]^) -> ()!lexer.JsonError {
    fs.write_bytes(path, data) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(lexer.JsonError.Io); }
    };
}

fn out_println(s: [u8]^) -> ()!lexer.JsonError {
    io.println(s) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(lexer.JsonError.Io); }
    };
}

fn load_document(path: [u8]^, byte_limit: i64) -> value.JsonDocument!lexer.JsonError {
    let raw = read_json_bytes(path)!;
    return value.parse(raw.as_slice(), byte_limit);
}

fn run_validate(file_path: [u8]^, byte_limit: i64) -> ()!lexer.JsonError {
    let doc = load_document(file_path, byte_limit)!;
    if doc.root < 0 {
        return .err(lexer.JsonError.UnexpectedToken);
    }
    return out_println("VALID");
}

fn run_format(
    file_path: [u8]^,
    has_out: bool,
    out_path: [u8]^,
    byte_limit: i64,
) -> ()!lexer.JsonError {
    let doc = load_document(file_path, byte_limit)!;
    let serialized = value.serialize_node(doc^, doc.root)!;
    if has_out {
        return write_json_bytes(out_path, serialized.as_slice());
    }
    return out_println(serialized.as_slice());
}

fn run_query(file_path: [u8]^, query: [u8]^, byte_limit: i64) -> ()!lexer.JsonError {
    let doc = load_document(file_path, byte_limit)!;
    let target_idx = value.query_path(doc^, query)!;
    let serialized = value.serialize_node(doc^, target_idx)!;
    return out_println(serialized.as_slice());
}

fn run_cli() -> ()!CliError {
    let argc = env.arg_count();
    if argc < 3 {
        return .err(CliError.BadArgs);
    }
    let cmd_arg = require_arg(1)!;
    let file_arg = require_arg(2)!;
    let cmd = cmd_arg.as_slice();
    let file_path = file_arg.as_slice();
    let byte_limit: i64 = 16777216;

    if lexer.bytes_eq(cmd, "validate") {
        if argc != 3 {
            return .err(CliError.BadArgs);
        }
        run_validate(file_path, byte_limit) match {
            .ok(_) => { return (); },
            .err(e) => { return .err(CliError.Json(e)); }
        };
    }

    if lexer.bytes_eq(cmd, "format") {
        if argc != 3 && argc != 4 {
            return .err(CliError.BadArgs);
        }
        if argc == 4 {
            let out_arg = require_arg(3)!;
            run_format(file_path, true, out_arg.as_slice(), byte_limit) match {
                .ok(_) => { return (); },
                .err(e) => { return .err(CliError.Json(e)); }
            };
        }
        run_format(file_path, false, "", byte_limit) match {
            .ok(_) => { return (); },
            .err(e) => { return .err(CliError.Json(e)); }
        };
    }

    if lexer.bytes_eq(cmd, "query") {
        if argc != 4 {
            return .err(CliError.BadArgs);
        }
        let query_arg = require_arg(3)!;
        run_query(file_path, query_arg.as_slice(), byte_limit) match {
            .ok(_) => { return (); },
            .err(e) => { return .err(CliError.Json(e)); }
        };
    }

    return .err(CliError.BadArgs);
}

fn main() -> i32 {
    run_cli() match {
        .ok(_) => { return 0; },
        .err(err) => {
            err match {
                CliError.BadArgs() => {
                    let _ = io.eprintln("usage: json-processor <validate|format|query> <file.json> [arg]");
                    return 2;
                },
                CliError.Json(e) => {
                    e match {
                        lexer.JsonError.UnexpectedChar() => { let _ = io.eprintln("error: unexpected character in JSON"); },
                        lexer.JsonError.UnterminatedString() => { let _ = io.eprintln("error: unterminated JSON string"); },
                        lexer.JsonError.InvalidEscape() => { let _ = io.eprintln("error: invalid escape in JSON string"); },
                        lexer.JsonError.InvalidNumber() => { let _ = io.eprintln("error: invalid JSON number"); },
                        lexer.JsonError.UnexpectedToken() => { let _ = io.eprintln("error: unexpected JSON token"); },
                        lexer.JsonError.TrailingTokens() => { let _ = io.eprintln("error: trailing data after JSON root"); },
                        lexer.JsonError.DepthLimit() => { let _ = io.eprintln("error: JSON nesting depth limit exceeded"); },
                        lexer.JsonError.KeyNotFound() => { let _ = io.eprintln("error: JSON object key not found"); },
                        lexer.JsonError.IndexOutOfBounds() => { let _ = io.eprintln("error: JSON array index out of bounds"); },
                        lexer.JsonError.InvalidQuery() => { let _ = io.eprintln("error: invalid JSON query path"); },
                        lexer.JsonError.InvalidUtf8() => { let _ = io.eprintln("error: invalid UTF-8 in JSON"); },
                        lexer.JsonError.Allocation() => { let _ = io.eprintln("error: allocation failed"); },
                        lexer.JsonError.Io() => { let _ = io.eprintln("error: JSON file I/O failed"); },
                    };
                    return 1;
                },
            }
        }
    };
}
