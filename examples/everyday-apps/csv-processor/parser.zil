// RFC-4180 CSV parser, column lookup, and canonical formatter.
import std.string;

pub enum CsvError {
    EmptyInput,
    UnterminatedQuote,
    InvalidQuoteEscape,
    ColumnCountMismatch,
    MissingColumn,
    InvalidNumber,
    InvalidUtf8,
    Capacity,
    Allocation,
    Io,
}

pub struct CsvRow {
    fields: Vec<string.String>,
}

pub struct CsvTable {
    headers: Vec<string.String>,
    rows: Vec<CsvRow>,
}

pub fn bytes_eq(a: [u8]^, b: [u8]^) -> bool {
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

pub fn row_len(row: CsvRow^) -> i64 {
    return row.fields.len();
}

pub fn row_field_bytes(row: CsvRow^, index: i64) -> [u8]^ {
    let cell = row.fields.at(index);
    return string.as_bytes(cell);
}

pub fn row_field_str(row: CsvRow^, index: i64) -> string.String^ {
    return row.fields.at(index);
}

pub fn row_field_clone(row: CsvRow^, index: i64, byte_limit: i64) -> string.String!CsvError {
    if index < 0 || index >= row.fields.len() {
        return .err(CsvError.MissingColumn);
    }
    let cell = row.fields.at(index);
    string.clone(cell, byte_limit) match {
        .ok(copy) => { return copy; },
        .err(_) => { return .err(CsvError.Capacity); }
    };
}

pub fn header_count(table: CsvTable^) -> i64 {
    return table.headers.len();
}

pub fn header_clone(table: CsvTable^, index: i64, byte_limit: i64) -> string.String!CsvError {
    if index < 0 || index >= table.headers.len() {
        return .err(CsvError.MissingColumn);
    }
    let hdr = table.headers.at(index);
    string.clone(hdr, byte_limit) match {
        .ok(copy) => { return copy; },
        .err(_) => { return .err(CsvError.Capacity); }
    };
}

pub fn row_count(table: CsvTable^) -> i64 {
    return table.rows.len();
}

pub fn row_at(table: CsvTable^, index: i64) -> CsvRow^ {
    return table.rows.at(index);
}

pub fn make_row(fields: Vec<string.String>) -> CsvRow {
    return CsvRow { fields: fields };
}

pub fn make_table(headers: Vec<string.String>, rows: Vec<CsvRow>) -> CsvTable {
    return CsvTable {
        headers: headers,
        rows: rows,
    };
}

pub fn push_byte(buf: Vec<u8>~, byte: u8) -> ()!CsvError {
    let cur = buf.len();
    if cur >= buf.capacity() {
        var next: i64 = 16;
        if cur >= 16 {
            if cur > 4611686018427387903 {
                return .err(CsvError.Capacity);
            }
            next = cur * 2;
        }
        if !buf.reserve(next) {
            return .err(CsvError.Allocation);
        }
    }
    buf.try_push(byte) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(CsvError.Allocation); }
    };
}

pub fn push_string(items: Vec<string.String>~, value: string.String) -> ()!CsvError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 {
                return .err(CsvError.Capacity);
            }
            next = cur * 2;
        }
        if !items.reserve(next) {
            return .err(CsvError.Allocation);
        }
    }
    items.try_push(value) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(CsvError.Allocation); }
    };
}

pub fn push_row(items: Vec<CsvRow>~, row: CsvRow) -> ()!CsvError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 {
                return .err(CsvError.Capacity);
            }
            next = cur * 2;
        }
        if !items.reserve(next) {
            return .err(CsvError.Allocation);
        }
    }
    items.try_push(row) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(CsvError.Allocation); }
    };
}

fn decode_cell(raw: [u8]^, byte_limit: i64) -> string.String!CsvError {
    string.from_utf8(raw, byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(CsvError.InvalidUtf8); }
    };
}

fn parse_record(input: [u8]^, pos: i64~, byte_limit: i64) -> Vec<string.String>!CsvError {
    var fields: Vec<string.String> = Vec.new();
    loop {
        var cell_buf: Vec<u8> = Vec.new();
        let at = pos.*;
        if at < input.len() && input[at] == 34u8 {
            // Quoted field.
            var cursor = at + 1;
            var closed = false;
            while cursor < input.len() {
                let ch = input[cursor];
                if ch == 34u8 {
                    if cursor + 1 < input.len() && input[cursor + 1] == 34u8 {
                        push_byte(cell_buf~, 34u8)!;
                        cursor += 2;
                    } else {
                        cursor += 1;
                        closed = true;
                        break;
                    }
                } else {
                    push_byte(cell_buf~, ch)!;
                    cursor += 1;
                }
            }
            if !closed {
                return .err(CsvError.UnterminatedQuote);
            }
            pos.* = cursor;
            if cursor < input.len() {
                let next = input[cursor];
                if next != 44u8 && next != 10u8 && next != 13u8 {
                    return .err(CsvError.InvalidQuoteEscape);
                }
            }
        } else {
            // Unquoted field.
            var cursor = at;
            while cursor < input.len() {
                let ch = input[cursor];
                if ch == 44u8 || ch == 10u8 || ch == 13u8 {
                    break;
                }
                if ch == 34u8 {
                    return .err(CsvError.InvalidQuoteEscape);
                }
                push_byte(cell_buf~, ch)!;
                cursor += 1;
            }
            pos.* = cursor;
        }

        let cell_str = decode_cell(cell_buf.as_slice(), byte_limit)!;
        push_string(fields~, cell_str)!;

        let end = pos.*;
        if end >= input.len() {
            break;
        }
        let delim = input[end];
        if delim == 44u8 {
            pos.* = end + 1;
        } else if delim == 13u8 {
            if end + 1 < input.len() && input[end + 1] == 10u8 {
                pos.* = end + 2;
            } else {
                pos.* = end + 1;
            }
            break;
        } else if delim == 10u8 {
            pos.* = end + 1;
            break;
        } else {
            return .err(CsvError.InvalidQuoteEscape);
        }
    }
    return fields;
}

pub fn parse_csv(input: [u8]^, byte_limit: i64) -> CsvTable!CsvError {
    if input.len() == 0 {
        return .err(CsvError.EmptyInput);
    }
    var pos: i64 = 0;
    let headers = parse_record(input, pos~, byte_limit)!;
    let col_count = headers.len();
    if col_count == 0 {
        return .err(CsvError.EmptyInput);
    }
    var rows: Vec<CsvRow> = Vec.new();
    while pos < input.len() {
        let fields = parse_record(input, pos~, byte_limit)!;
        if fields.len() != col_count {
            return .err(CsvError.ColumnCountMismatch);
        }
        push_row(rows~, CsvRow { fields: fields })!;
    }
    return CsvTable {
        headers: headers,
        rows: rows,
    };
}

pub fn find_column(table: CsvTable^, name: [u8]^) -> i64!CsvError {
    var idx: i64 = 0;
    let count = table.headers.len();
    while idx < count {
        let header = table.headers.at(idx);
        if bytes_eq(string.as_bytes(header), name) {
            return idx;
        }
        idx += 1;
    }
    return .err(CsvError.MissingColumn);
}

fn needs_quoting(field: [u8]^) -> bool {
    var at: i64 = 0;
    while at < field.len() {
        let ch = field[at];
        if ch == 44u8 || ch == 34u8 || ch == 10u8 || ch == 13u8 {
            return true;
        }
        at += 1;
    }
    return false;
}

fn format_field(out: Vec<u8>~, field: [u8]^) -> ()!CsvError {
    if needs_quoting(field) {
        push_byte(out, 34u8)!;
        var at: i64 = 0;
        while at < field.len() {
            let ch = field[at];
            if ch == 34u8 {
                push_byte(out, 34u8)!;
                push_byte(out, 34u8)!;
            } else {
                push_byte(out, ch)!;
            }
            at += 1;
        }
        push_byte(out, 34u8)!;
    } else {
        var at: i64 = 0;
        while at < field.len() {
            push_byte(out, field[at])!;
            at += 1;
        }
    }
    return ();
}

fn format_fields(out: Vec<u8>~, fields: Vec<string.String>^) -> ()!CsvError {
    var idx: i64 = 0;
    let count = fields.len();
    while idx < count {
        if idx > 0 {
            push_byte(out, 44u8)!;
        }
        let cell = fields.at(idx);
        format_field(out, string.as_bytes(cell))!;
        idx += 1;
    }
    push_byte(out, 10u8)!;
    return ();
}

pub fn format_csv(table: CsvTable^) -> Vec<u8>!CsvError {
    var out: Vec<u8> = Vec.new();
    format_fields(out~, table.headers^)!;
    var row_idx: i64 = 0;
    let row_count = table.rows.len();
    while row_idx < row_count {
        let row = table.rows.at(row_idx);
        format_fields(out~, row.fields^)!;
        row_idx += 1;
    }
    return out;
}
