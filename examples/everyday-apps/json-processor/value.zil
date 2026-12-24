// Recursive-descent JSON parser, owning tagged AST, path querying, and canonical serializer.
import std.int;
import std.string;
import lexer;

pub struct JsonField {
    pub key: string.String,
    pub value: i64,
}

pub struct JsonArray {
    items: Vec<i64>,
}

pub struct JsonObject {
    fields: Vec<JsonField>,
}

pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Decimal(string.String),
    Str(string.String),
    Array(JsonArray),
    Object(JsonObject),
}

pub struct JsonDocument {
    nodes: Vec<JsonValue>,
    pub root: i64,
}

fn push_node(nodes: Vec<JsonValue>~, val: JsonValue) -> i64!lexer.JsonError {
    let idx = nodes.len();
    if idx >= nodes.capacity() {
        var next: i64 = 16;
        if idx >= 16 {
            if idx > 4611686018427387903 {
                return .err(lexer.JsonError.Allocation);
            }
            next = idx * 2;
        }
        if !nodes.reserve(next) {
            return .err(lexer.JsonError.Allocation);
        }
    }
    nodes.try_push(val) match {
        .ok(()) => { return idx; },
        .err(_) => { return .err(lexer.JsonError.Allocation); }
    };
}

fn push_i64(items: Vec<i64>~, val: i64) -> ()!lexer.JsonError {
    let cur = items.len();
    if cur >= items.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 {
                return .err(lexer.JsonError.Allocation);
            }
            next = cur * 2;
        }
        if !items.reserve(next) {
            return .err(lexer.JsonError.Allocation);
        }
    }
    items.try_push(val) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(lexer.JsonError.Allocation); }
    };
}

fn push_field(fields: Vec<JsonField>~, field: JsonField) -> ()!lexer.JsonError {
    let cur = fields.len();
    if cur >= fields.capacity() {
        var next: i64 = 8;
        if cur >= 8 {
            if cur > 4611686018427387903 {
                return .err(lexer.JsonError.Allocation);
            }
            next = cur * 2;
        }
        if !fields.reserve(next) {
            return .err(lexer.JsonError.Allocation);
        }
    }
    fields.try_push(field) match {
        .ok(()) => { return (); },
        .err(_) => { return .err(lexer.JsonError.Allocation); }
    };
}

fn is_token(tok: lexer.Token, kind: lexer.TokenKind) -> bool {
    tok.kind match {
        lexer.TokenKind.LBrace() => { kind match { lexer.TokenKind.LBrace() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.RBrace() => { kind match { lexer.TokenKind.RBrace() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.LBracket() => { kind match { lexer.TokenKind.LBracket() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.RBracket() => { kind match { lexer.TokenKind.RBracket() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.Colon() => { kind match { lexer.TokenKind.Colon() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.Comma() => { kind match { lexer.TokenKind.Comma() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.True() => { kind match { lexer.TokenKind.True() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.False() => { kind match { lexer.TokenKind.False() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.Null() => { kind match { lexer.TokenKind.Null() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.String() => { kind match { lexer.TokenKind.String() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.Number() => { kind match { lexer.TokenKind.Number() => { return true; }, _ => { return false; } } },
        lexer.TokenKind.Eof() => { kind match { lexer.TokenKind.Eof() => { return true; }, _ => { return false; } } },
    };
}

fn has_decimal_or_exp(slice: [u8]^) -> bool {
    var at: i64 = 0;
    while at < slice.len() {
        let ch = slice[at];
        if ch == 46u8 || ch == 101u8 || ch == 69u8 {
            return true;
        }
        at += 1;
    }
    return false;
}

fn decode_decimal(raw: [u8]^, byte_limit: i64) -> string.String!lexer.JsonError {
    string.from_utf8(raw, byte_limit) match {
        .ok(s) => { return s; },
        .err(_) => { return .err(lexer.JsonError.InvalidUtf8); }
    };
}

fn parse_index(segment: [u8]^) -> i64!lexer.JsonError {
    int.parse_i64(segment) match {
        .ok(n) => { return n; },
        .err(_) => { return .err(lexer.JsonError.InvalidQuery); }
    };
}

fn parse_value(
    src: [u8]^,
    tokens: Vec<lexer.Token>^,
    pos: i64~,
    nodes: Vec<JsonValue>~,
    depth: i64,
    byte_limit: i64,
) -> i64!lexer.JsonError {
    if depth > 64 {
        return .err(lexer.JsonError.DepthLimit);
    }
    let idx = pos.*;
    if idx >= tokens.len() {
        return .err(lexer.JsonError.UnexpectedToken);
    }
    let tok = tokens.at(idx).*;
    tok.kind match {
        lexer.TokenKind.Null() => {
            pos.* = idx + 1;
            return push_node(nodes, JsonValue.Null);
        },
        lexer.TokenKind.True() => {
            pos.* = idx + 1;
            return push_node(nodes, JsonValue.Bool(true));
        },
        lexer.TokenKind.False() => {
            pos.* = idx + 1;
            return push_node(nodes, JsonValue.Bool(false));
        },
        lexer.TokenKind.String() => {
            pos.* = idx + 1;
            let s = lexer.unescape_string(src, tok.start, tok.end, byte_limit)!;
            return push_node(nodes, JsonValue.Str(s));
        },
        lexer.TokenKind.Number() => {
            pos.* = idx + 1;
            let raw = src[tok.start..tok.end]^;
            if !has_decimal_or_exp(raw) {
                int.parse_i64(raw) match {
                    .ok(n) => { return push_node(nodes, JsonValue.Int(n)); },
                    .err(_) => {}
                };
            }
            let num_str = decode_decimal(raw, byte_limit)!;
            return push_node(nodes, JsonValue.Decimal(num_str));
        },
        lexer.TokenKind.LBracket() => {
            pos.* = idx + 1;
            var items: Vec<i64> = Vec.new();
            let first = tokens.at(pos.*).*;
            if is_token(first, lexer.TokenKind.RBracket) {
                pos.* = pos.* + 1;
                return push_node(nodes, JsonValue.Array(JsonArray { items: items }));
            }
            loop {
                let elem_idx = parse_value(src, tokens, pos, nodes, depth + 1, byte_limit)!;
                push_i64(items~, elem_idx)!;
                let next = tokens.at(pos.*).*;
                if is_token(next, lexer.TokenKind.Comma) {
                    pos.* = pos.* + 1;
                } else if is_token(next, lexer.TokenKind.RBracket) {
                    pos.* = pos.* + 1;
                    break;
                } else {
                    return .err(lexer.JsonError.UnexpectedToken);
                }
            }
            return push_node(nodes, JsonValue.Array(JsonArray { items: items }));
        },
        lexer.TokenKind.LBrace() => {
            pos.* = idx + 1;
            var fields: Vec<JsonField> = Vec.new();
            let first = tokens.at(pos.*).*;
            if is_token(first, lexer.TokenKind.RBrace) {
                pos.* = pos.* + 1;
                return push_node(nodes, JsonValue.Object(JsonObject { fields: fields }));
            }
            loop {
                let key_tok = tokens.at(pos.*).*;
                if !is_token(key_tok, lexer.TokenKind.String) {
                    return .err(lexer.JsonError.UnexpectedToken);
                }
                pos.* = pos.* + 1;
                let key_str = lexer.unescape_string(src, key_tok.start, key_tok.end, byte_limit)!;
                let colon_tok = tokens.at(pos.*).*;
                if !is_token(colon_tok, lexer.TokenKind.Colon) {
                    return .err(lexer.JsonError.UnexpectedToken);
                }
                pos.* = pos.* + 1;
                let val_idx = parse_value(src, tokens, pos, nodes, depth + 1, byte_limit)!;
                push_field(fields~, JsonField { key: key_str, value: val_idx })!;
                let next = tokens.at(pos.*).*;
                if is_token(next, lexer.TokenKind.Comma) {
                    pos.* = pos.* + 1;
                } else if is_token(next, lexer.TokenKind.RBrace) {
                    pos.* = pos.* + 1;
                    break;
                } else {
                    return .err(lexer.JsonError.UnexpectedToken);
                }
            }
            return push_node(nodes, JsonValue.Object(JsonObject { fields: fields }));
        },
        _ => {
            return .err(lexer.JsonError.UnexpectedToken);
        }
    };
}

pub fn parse(src: [u8]^, byte_limit: i64) -> JsonDocument!lexer.JsonError {
    let tokens = lexer.tokenize(src)!;
    var nodes: Vec<JsonValue> = Vec.new();
    var pos: i64 = 0;
    let root = parse_value(src, tokens^, pos~, nodes~, 0, byte_limit)!;
    let end_tok = tokens.at(pos).*;
    if !is_token(end_tok, lexer.TokenKind.Eof) {
        return .err(lexer.JsonError.TrailingTokens);
    }
    return JsonDocument {
        nodes: nodes,
        root: root,
    };
}

fn step_query(doc: JsonDocument^, cur: i64, segment: [u8]^) -> i64!lexer.JsonError {
    if segment.len() == 0 {
        return .err(lexer.JsonError.InvalidQuery);
    }
    let node = doc.nodes.at(cur);
    node.* match {
        JsonValue.Object(obj^) => {
            var idx: i64 = 0;
            let count = obj.fields.len();
            while idx < count {
                let field = obj.fields.at(idx);
                if lexer.bytes_eq(string.as_bytes(field.key^), segment) {
                    return field.value;
                }
                idx += 1;
            }
            return .err(lexer.JsonError.KeyNotFound);
        },
        JsonValue.Array(arr^) => {
            let elem_pos = parse_index(segment)!;
            if elem_pos < 0 || elem_pos >= arr.items.len() {
                return .err(lexer.JsonError.IndexOutOfBounds);
            }
            return arr.items.at(elem_pos).*;
        },
        _ => {
            return .err(lexer.JsonError.InvalidQuery);
        }
    };
}

pub fn query_path(doc: JsonDocument^, path: [u8]^) -> i64!lexer.JsonError {
    if path.len() == 0 || (path.len() == 1 && path[0] == 46u8) {
        return doc.root;
    }
    var at: i64 = 0;
    if path[0] == 46u8 {
        at = 1;
    }
    var cur = doc.root;
    while at < path.len() {
        let start = at;
        while at < path.len() && path[at] != 46u8 {
            at += 1;
        }
        cur = step_query(doc, cur, path[start..at]^)!;
        if at < path.len() && path[at] == 46u8 {
            at += 1;
            if at == path.len() {
                return .err(lexer.JsonError.InvalidQuery);
            }
        }
    }
    return cur;
}

fn hex_digit(nibble: u8) -> u8 {
    if nibble < 10u8 {
        return 48u8 + nibble;
    }
    return 87u8 + nibble;
}

fn write_escaped_string(out: Vec<u8>~, bytes: [u8]^) -> ()!lexer.JsonError {
    lexer.push_byte(out, 34u8)!;
    var at: i64 = 0;
    while at < bytes.len() {
        let ch = bytes[at];
        if ch == 34u8 {
            lexer.push_slice(out, "\\\"")!;
        } else if ch == 92u8 {
            lexer.push_slice(out, "\\\\")!;
        } else if ch == 8u8 {
            lexer.push_slice(out, "\\b")!;
        } else if ch == 12u8 {
            lexer.push_slice(out, "\\f")!;
        } else if ch == 10u8 {
            lexer.push_slice(out, "\\n")!;
        } else if ch == 13u8 {
            lexer.push_slice(out, "\\r")!;
        } else if ch == 9u8 {
            lexer.push_slice(out, "\\t")!;
        } else if ch < 32u8 {
            lexer.push_slice(out, "\\u00")!;
            lexer.push_byte(out, hex_digit(ch / 16u8))!;
            lexer.push_byte(out, hex_digit(ch % 16u8))!;
        } else {
            lexer.push_byte(out, ch)!;
        }
        at += 1;
    }
    lexer.push_byte(out, 34u8)!;
    return ();
}

fn write_node(doc: JsonDocument^, node_idx: i64, out: Vec<u8>~, depth: i64) -> ()!lexer.JsonError {
    if depth > 64 {
        return .err(lexer.JsonError.DepthLimit);
    }
    let node = doc.nodes.at(node_idx);
    node.* match {
        JsonValue.Null() => {
            lexer.push_slice(out, "null")!
        },
        JsonValue.Bool(b) => {
            if b {
                lexer.push_slice(out, "true")!;
            } else {
                lexer.push_slice(out, "false")!;
            }
        },
        JsonValue.Int(n) => {
            let dec = int.format_i64(n);
            lexer.push_slice(out, dec.bytes[0..dec.len]^)!
        },
        JsonValue.Decimal(s^) => {
            lexer.push_slice(out, string.as_bytes(s))!
        },
        JsonValue.Str(s^) => {
            write_escaped_string(out, string.as_bytes(s))!
        },
        JsonValue.Array(arr^) => {
            lexer.push_byte(out, 91u8)!;
            var idx: i64 = 0;
            let count = arr.items.len();
            while idx < count {
                if idx > 0 {
                    lexer.push_byte(out, 44u8)!;
                }
                let child = arr.items.at(idx).*;
                write_node(doc, child, out, depth + 1)!;
                idx += 1;
            }
            lexer.push_byte(out, 93u8)!
        },
        JsonValue.Object(obj^) => {
            lexer.push_byte(out, 123u8)!;
            var idx: i64 = 0;
            let count = obj.fields.len();
            while idx < count {
                if idx > 0 {
                    lexer.push_byte(out, 44u8)!;
                }
                let field = obj.fields.at(idx);
                write_escaped_string(out, string.as_bytes(field.key^))!;
                lexer.push_byte(out, 58u8)!;
                write_node(doc, field.value, out, depth + 1)!;
                idx += 1;
            }
            lexer.push_byte(out, 125u8)!
        },
    };
    return ();
}

pub fn serialize_node(doc: JsonDocument^, node_idx: i64) -> Vec<u8>!lexer.JsonError {
    var out: Vec<u8> = Vec.new();
    write_node(doc, node_idx, out~, 0)!;
    return out;
}
