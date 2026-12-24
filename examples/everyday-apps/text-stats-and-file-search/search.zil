// Substring line search across UTF-8 text content.
import std.io;
import std.string;

pub enum SearchError {
    InvalidQuery,
    InvalidUtf8,
    Capacity,
    Io,
}

fn map_print(s: [u8]^) -> ()!SearchError {
    io.print(s) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(SearchError.Io); }
    };
}

fn map_println(s: [u8]^) -> ()!SearchError {
    io.println(s) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(SearchError.Io); }
    };
}

fn map_print_i64(n: i64) -> ()!SearchError {
    io.print_i64(n) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(SearchError.Io); }
    };
}

fn split_lines(content: string.String^, byte_limit: i64) -> Vec<string.String>!SearchError {
    string.lines(content, byte_limit) match {
        .ok(v) => { return v; },
        .err(_) => { return .err(SearchError.Capacity); }
    };
}

fn line_contains(line: string.String^, query: [u8]^) -> bool!SearchError {
    string.contains(line, query) match {
        .ok(v) => { return v; },
        .err(_) => { return .err(SearchError.InvalidUtf8); }
    };
}

fn line_trim(line: string.String^, byte_limit: i64) -> string.String!SearchError {
    string.trim(line, byte_limit) match {
        .ok(v) => { return v; },
        .err(_) => { return .err(SearchError.Capacity); }
    };
}

pub fn search_content(
    display_path: [u8]^,
    content: string.String^,
    query: [u8]^,
    byte_limit: i64,
) -> i64!SearchError {
    if query.len() == 0 {
        return .err(SearchError.InvalidQuery);
    }
    let lines = split_lines(content, byte_limit)!;
    var matches: i64 = 0;
    var idx: i64 = 0;
    let total_lines = lines.len();
    while idx < total_lines {
        let line = lines.at(idx);
        let found = line_contains(line, query)!;
        if found {
            let trimmed = line_trim(line, byte_limit)!;
            map_print("MATCH ")!;
            map_print(display_path)!;
            map_print(":")!;
            map_print_i64(idx + 1)!;
            map_print(":")!;
            map_println(string.as_bytes(trimmed^))!;
            matches += 1;
        }
        idx += 1;
    }
    return matches;
}
