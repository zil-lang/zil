import std.utf8;
import std.iter;

pub enum Error { InvalidUtf8, Range, Capacity, Allocation, Internal, InvalidScalar, }
// The private buffer is always initialized, owned, and valid UTF-8.
pub struct String { data: Vec<u8>, }

// Zero-copy borrowed view of valid UTF-8 text tied to source region `@a`.
// The private byte slice is guaranteed to be valid UTF-8 at all times.
pub struct Str<@a> { bytes: [u8]^a, }

pub fn empty() -> String { return String { data: Vec.new() }; }

// Private trusted-UTF-8 helpers used strictly on `String.data` and `Str<@a>.bytes`
// whose UTF-8 validity is maintained privately by this module.
fn count_scalars_trusted(bytes: [u8]^) -> i64 {
    var count: i64 = 0;
    var at: i64 = 0;
    while at < bytes.len() {
        if (bytes[at] & 192u8) != 128u8 { count += 1; }
        at += 1;
    }
    return count;
}

fn is_char_boundary_trusted(bytes: [u8]^, offset: i64) -> bool {
    if offset < 0 || offset > bytes.len() { return false; }
    if offset == bytes.len() { return true; }
    return (bytes[offset] & 192u8) != 128u8;
}

fn next_trusted(bytes: [u8]^, at: i64) -> i64 {
    let first = bytes[at];
    if first < 128u8 { return at + 1; }
    if first < 224u8 { return at + 2; }
    if first < 240u8 { return at + 3; }
    return at + 4;
}

fn byte_offset_of_scalar_trusted(bytes: [u8]^, target: i64) -> i64 {
    if target < 0 { return -1; }
    if target == 0 { return 0; }
    var count: i64 = 0;
    var at: i64 = 0;
    while at < bytes.len() {
        at = next_trusted(bytes, at);
        count += 1;
        if count == target { return at; }
    }
    return -1;
}

fn locate_trusted(bytes: [u8]^, begin: i64, end: i64) -> utf8.Bounds {
    if begin < 0 || end < begin { return utf8.Bounds { first: -1, last: -1, count: 0, error: -1 }; }
    var first: i64 = -1;
    var last: i64 = -1;
    var count: i64 = 0;
    var at: i64 = 0;
    if begin == 0 { first = 0; }
    if end == 0 { return utf8.Bounds { first: first, last: 0, count: 0, error: -1 }; }
    while at < bytes.len() {
        at = next_trusted(bytes, at);
        count += 1;
        if count == begin { first = at; }
        if count == end {
            last = at;
            return utf8.Bounds { first: first, last: last, count: count, error: -1 };
        }
    }
    return utf8.Bounds { first: first, last: last, count: count, error: -1 };
}

fn from_trusted_utf8(source: [u8]^, byte_limit: i64) -> String!Error {
    if byte_limit < 0 || source.len() > byte_limit { return .err(Error.Capacity); }
    var data: Vec<u8> = Vec.new();
    if source.len() > 0 {
        if !data.reserve(source.len()) { return .err(Error.Allocation); }
        var at: i64 = 0;
        while at < source.len() {
            data.push(source[at]);
            at += 1;
        }
    }
    return String { data: data };
}

pub fn from_utf8(source: [u8]^, byte_limit: i64) -> String!Error {
    if !utf8.is_valid(source) { return .err(Error.InvalidUtf8); }
    return from_trusted_utf8(source, byte_limit);
}

pub fn byte_len(value: String^) -> i64 { return value.data.len(); }
pub fn scalar_len(value: String^) -> i64 { return count_scalars_trusted(value.data.as_slice()); }
pub fn capacity(value: String^) -> i64 { return value.data.capacity(); }
pub fn as_bytes(value: String^) -> [u8]^ { return value.data.as_slice(); }
pub fn as_str<@a>(value: String^a) -> Str<@a> { return Str::<@a> { bytes: value.data.as_slice() }; }
pub fn into_bytes(value: String) -> Vec<u8> { return value.data; }
pub fn clone(value: String^, byte_limit: i64) -> String!Error { return from_trusted_utf8(value.data.as_slice(), byte_limit); }

// Validate UTF-8 once and return a zero-copy borrowed text view.
pub fn str_from_utf8<@a>(source: [u8]^a) -> Str<@a>!Error {
    if !utf8.is_valid(source) { return .err(Error.InvalidUtf8); }
    return Str::<@a> { bytes: source };
}

pub fn str_as_bytes<@a>(view: Str<@a>) -> [u8]^a { return view.bytes; }
pub fn str_byte_len<@a>(view: Str<@a>) -> i64 { return view.bytes.len(); }
pub fn str_is_empty<@a>(view: Str<@a>) -> bool { return view.bytes.len() == 0; }
pub fn str_scalar_len<@a>(view: Str<@a>) -> i64 { return count_scalars_trusted(view.bytes); }
pub fn str_to_string<@a>(view: Str<@a>, byte_limit: i64) -> String!Error {
    return from_trusted_utf8(view.bytes, byte_limit);
}

// begin/end count Unicode scalars, not bytes or grapheme clusters.
pub fn replace(value: String~, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> ()!Error {
    if !utf8.is_valid(insertion) { return .err(Error.InvalidUtf8); }
    let old_length = value.data.len();
    let bounds = locate_trusted(value.data.as_slice(), begin, end);
    if begin < 0 || end < begin || bounds.first < 0 || bounds.last < 0 { return .err(Error.Range); }
    let kept = old_length - (bounds.last - bounds.first);
    if insertion.len() > 9223372036854775807 - kept { return .err(Error.Capacity); }
    let length = kept + insertion.len();
    if byte_limit < 0 || length > byte_limit { return .err(Error.Capacity); }
    if length > old_length {
        if !value.data.reserve(length) { return .err(Error.Allocation); }
        var at = old_length;
        while at < length { value.data.push(0u8); at += 1; }
    }
    let slice = value.data.as_mut_slice();
    let delta = insertion.len() - (bounds.last - bounds.first);
    if delta > 0 {
        var at = old_length;
        while at > bounds.last { at -= 1; slice[at + delta] = slice[at]; }
    } else if delta < 0 {
        var at = bounds.last;
        while at < old_length { slice[at + delta] = slice[at]; at += 1; }
    }
    var pos: i64 = 0;
    while pos < insertion.len() { slice[bounds.first + pos] = insertion[pos]; pos += 1; }
    if length < old_length { value.data.truncate(length); }
    return ();
}

pub fn append(value: String~, insertion: [u8]^, byte_limit: i64) -> ()!Error {
    if !utf8.is_valid(insertion) { return .err(Error.InvalidUtf8); }
    if byte_limit < 0 || value.data.len() > byte_limit { return .err(Error.Capacity); }
    return append_bytes_bounded(value.data~, insertion, byte_limit);
}

pub fn clear(value: String~) { value.data.truncate(0); }
pub fn scalar_at(value: String^, byte_offset: i64) -> utf8.Scalar { return utf8.decode(value.data.as_slice(), byte_offset); }

// Index by Unicode scalar position. A byte offset can be used with scalar_at.
pub fn scalar_at_index(value: String^, index: i64) -> i32!Error {
    if index < 0 || index == 9223372036854775807 { return .err(Error.Range); }
    let view = value.data.as_slice();
    let offset = byte_offset_of_scalar_trusted(view, index);
    if offset < 0 || offset >= view.len() { return .err(Error.Range); }
    let decoded = utf8.decode(view, offset);
    if decoded.status != 1 { return .err(Error.Internal); }
    return decoded.value;
}

pub fn is_empty(value: String^) -> bool { return byte_len(value) == 0; }

fn compare_bytes(a: [u8]^, b: [u8]^) -> i32 {
    var at: i64 = 0;
    while at < a.len() && at < b.len() {
        if a[at] < b[at] { return -1; }
        if a[at] > b[at] { return 1; }
        at += 1;
    }
    if a.len() < b.len() { return -1; }
    if a.len() > b.len() { return 1; }
    return 0;
}

// UTF-8 preserves Unicode scalar order in lexicographic byte order.
// Return -1, 0, or 1; no normalization or locale collation is performed.
pub fn compare(left: String^, right: String^) -> i32 {
    return compare_bytes(left.data.as_slice(), right.data.as_slice());
}

pub fn str_compare<@a, @b>(left: Str<@a>, right: Str<@b>) -> i32 {
    return compare_bytes(left.bytes, right.bytes);
}

pub fn str_eq<@a, @b>(left: Str<@a>, right: Str<@b>) -> bool {
    if left.bytes.len() != right.bytes.len() { return false; }
    var at: i64 = 0;
    while at < left.bytes.len() {
        if left.bytes[at] != right.bytes[at] { return false; }
        at += 1;
    }
    return true;
}

fn is_ascii_whitespace(byte: u8) -> bool {
    return byte == 32u8 || byte == 9u8 || byte == 13u8 || byte == 10u8;
}

fn bytes_match_at(haystack: [u8]^, offset: i64, needle: [u8]^) -> bool {
    if needle.len() > haystack.len() - offset { return false; }
    var at: i64 = 0;
    while at < needle.len() {
        if haystack[offset + at] != needle[at] { return false; }
        at += 1;
    }
    return true;
}

fn find_bytes_from(haystack: [u8]^, start_byte: i64, needle: [u8]^) -> i64 {
    let nlen = needle.len();
    if nlen == 0 { return start_byte; }
    if start_byte > haystack.len() || nlen > haystack.len() - start_byte { return -1; }
    let limit = haystack.len() - nlen;
    let first = needle[0];
    var at = start_byte;
    while at <= limit {
        if haystack[at] == first {
            var part: i64 = 1;
            while part < nlen && haystack[at + part] == needle[part] { part += 1; }
            if part == nlen { return at; }
        }
        at += 1;
    }
    return -1;
}

// Return the scalar index of the first match at or after start, or -1.
// The needle is fully validated even when the haystack is empty or start is
// beyond its last possible match. Empty needles match at start, including end.
pub fn find_from(value: String^, needle: [u8]^, start: i64) -> i64!Error {
    if !utf8.is_valid(needle) { return .err(Error.InvalidUtf8); }
    let haystack = value.data.as_slice();
    let start_byte = byte_offset_of_scalar_trusted(haystack, start);
    if start < 0 || start_byte < 0 { return .err(Error.Range); }
    let match_byte = find_bytes_from(haystack, start_byte, needle);
    if match_byte < 0 { return i64(-1); }
    if match_byte == start_byte { return start; }
    return start + count_scalars_trusted(haystack[start_byte..match_byte]^);
}

pub fn find(value: String^, needle: [u8]^) -> i64!Error {
    return find_from(value, needle, 0);
}

pub fn reserve(value: String~, capacity: i64, byte_limit: i64) -> ()!Error {
    if capacity < 0 || byte_limit < 0 || capacity > byte_limit { return .err(Error.Capacity); }
    if !value.data.reserve(capacity) { return .err(Error.Allocation); }
    return ();
}

pub fn push_scalar(value: String~, scalar: i32, byte_limit: i64) -> ()!Error {
    let width = utf8.encoded_len(scalar);
    if width == 0 { return .err(Error.InvalidScalar); }
    if byte_limit < 0 || value.data.len() > byte_limit { return .err(Error.Capacity); }
    var encoded = [0u8, 0u8, 0u8, 0u8];
    if utf8.encode(scalar, encoded[..]~) != width { return .err(Error.Internal); }
    return append_bytes_bounded(value.data~, encoded[..width]^, byte_limit);
}

pub fn truncate(value: String~, scalar_count: i64) -> ()!Error {
    let offset = byte_offset_of_scalar_trusted(value.data.as_slice(), scalar_count);
    if scalar_count < 0 || offset < 0 { return .err(Error.Range); }
    if !value.data.truncate(offset) { return .err(Error.Internal); }
    return ();
}

pub fn substring(value: String^, begin: i64, end: i64, byte_limit: i64) -> String!Error {
    let view = value.data.as_slice();
    let bounds = locate_trusted(view, begin, end);
    if begin < 0 || end < begin || bounds.first < 0 || bounds.last < 0 { return .err(Error.Range); }
    return from_trusted_utf8(view[bounds.first..bounds.last]^, byte_limit);
}

fn push_part(items: Vec<String>~, item: String) -> ()!Error {
    let length = items.len();
    let cap = items.capacity();
    if length >= cap {
        if length >= 9223372036854775807 { return .err(Error.Capacity); }
        var next: i64 = 4;
        if cap >= 4 {
            if cap > 4611686018427387903 { next = 9223372036854775807; }
            else { next = cap * 2; }
        }
        if !items.reserve(next) { return .err(Error.Allocation); }
    }
    items.try_push(item) match {
        .ok(_) => { return (); },
        .err(_) => { return .err(Error.Internal); }
    };
}

fn append_bytes_bounded(out: Vec<u8>~, slice: [u8]^, byte_limit: i64) -> ()!Error {
    let cur = out.len();
    if slice.len() > byte_limit - cur { return .err(Error.Capacity); }
    let needed = cur + slice.len();
    if needed > out.capacity() {
        var next = out.capacity();
        if next < 16 { next = 16; }
        if next > byte_limit { next = byte_limit; }
        while next < needed {
            if next > byte_limit / 2 { next = byte_limit; break; }
            next *= 2;
        }
        if next < needed { next = needed; }
        if !out.reserve(next) { return .err(Error.Allocation); }
    }
    var at: i64 = 0;
    while at < slice.len() {
        out.push(slice[at]);
        at += 1;
    }
    return ();
}

// Prefix/suffix/substring predicates validate the pattern as UTF-8 even when
// value is empty or shorter than the pattern.
pub fn starts_with(value: String^, prefix: [u8]^) -> bool!Error {
    if !utf8.is_valid(prefix) { return .err(Error.InvalidUtf8); }
    let view = value.data.as_slice();
    return bytes_match_at(view, 0, prefix);
}

pub fn ends_with(value: String^, suffix: [u8]^) -> bool!Error {
    if !utf8.is_valid(suffix) { return .err(Error.InvalidUtf8); }
    let view = value.data.as_slice();
    if suffix.len() > view.len() { return false; }
    return bytes_match_at(view, view.len() - suffix.len(), suffix);
}

pub fn contains(value: String^, needle: [u8]^) -> bool!Error {
    if !utf8.is_valid(needle) { return .err(Error.InvalidUtf8); }
    return find_bytes_from(value.data.as_slice(), 0, needle) >= 0;
}

// Borrowed-view predicates and zero-copy slicing / trimming / splitting.
pub fn str_starts_with<@a, @b>(view: Str<@a>, prefix: Str<@b>) -> bool {
    return bytes_match_at(view.bytes, 0, prefix.bytes);
}

pub fn str_ends_with<@a, @b>(view: Str<@a>, suffix: Str<@b>) -> bool {
    if suffix.bytes.len() > view.bytes.len() { return false; }
    return bytes_match_at(view.bytes, view.bytes.len() - suffix.bytes.len(), suffix.bytes);
}

pub fn str_find_byte<@a, @b>(view: Str<@a>, needle: Str<@b>) -> i64 {
    return find_bytes_from(view.bytes, 0, needle.bytes);
}

pub fn str_contains<@a, @b>(view: Str<@a>, needle: Str<@b>) -> bool {
    return find_bytes_from(view.bytes, 0, needle.bytes) >= 0;
}

pub fn str_find<@a, @b>(view: Str<@a>, needle: Str<@b>) -> i64 {
    let match_byte = find_bytes_from(view.bytes, 0, needle.bytes);
    if match_byte < 0 { return -1; }
    if match_byte == 0 { return 0; }
    return count_scalars_trusted(view.bytes[0..match_byte]^);
}

pub fn str_trim_start<@a>(view: Str<@a>) -> Str<@a> {
    var begin: i64 = 0;
    while begin < view.bytes.len() && is_ascii_whitespace(view.bytes[begin]) { begin += 1; }
    return Str::<@a> { bytes: view.bytes[begin..view.bytes.len()]^ };
}

pub fn str_trim_end<@a>(view: Str<@a>) -> Str<@a> {
    var end = view.bytes.len();
    while end > 0 && is_ascii_whitespace(view.bytes[end - 1]) { end -= 1; }
    return Str::<@a> { bytes: view.bytes[0..end]^ };
}

pub fn str_trim<@a>(view: Str<@a>) -> Str<@a> {
    var begin: i64 = 0;
    while begin < view.bytes.len() && is_ascii_whitespace(view.bytes[begin]) { begin += 1; }
    var end = view.bytes.len();
    while end > begin && is_ascii_whitespace(view.bytes[end - 1]) { end -= 1; }
    return Str::<@a> { bytes: view.bytes[begin..end]^ };
}

pub fn str_strip_prefix<@a, @b>(view: Str<@a>, prefix: Str<@b>) -> Option<Str<@a>> {
    if !bytes_match_at(view.bytes, 0, prefix.bytes) {
        return Option::<Str<@a>>.None();
    }
    return Option::<Str<@a>>.Some(Str::<@a> { bytes: view.bytes[prefix.bytes.len()..view.bytes.len()]^ });
}

pub fn str_strip_suffix<@a, @b>(view: Str<@a>, suffix: Str<@b>) -> Option<Str<@a>> {
    if suffix.bytes.len() > view.bytes.len() {
        return Option::<Str<@a>>.None();
    }
    let split = view.bytes.len() - suffix.bytes.len();
    if !bytes_match_at(view.bytes, split, suffix.bytes) {
        return Option::<Str<@a>>.None();
    }
    return Option::<Str<@a>>.Some(Str::<@a> { bytes: view.bytes[0..split]^ });
}

pub fn str_split_once<@a, @b>(view: Str<@a>, sep: Str<@b>) -> Option<(Str<@a>, Str<@a>)> {
    let at = find_bytes_from(view.bytes, 0, sep.bytes);
    if at < 0 {
        return Option::<(Str<@a>, Str<@a>)>.None();
    }
    let left = Str::<@a> { bytes: view.bytes[0..at]^ };
    let right = Str::<@a> { bytes: view.bytes[at + sep.bytes.len()..view.bytes.len()]^ };
    return Option::<(Str<@a>, Str<@a>)>.Some((left, right));
}

pub fn str_slice_bytes<@a>(view: Str<@a>, begin: i64, end: i64) -> Str<@a>!Error {
    if begin < 0 || end < begin || end > view.bytes.len() { return .err(Error.Range); }
    if !is_char_boundary_trusted(view.bytes, begin) || !is_char_boundary_trusted(view.bytes, end) {
        return .err(Error.Range);
    }
    return Str::<@a> { bytes: view.bytes[begin..end]^ };
}

pub fn str_substring<@a>(view: Str<@a>, begin: i64, end: i64) -> Str<@a>!Error {
    let bounds = locate_trusted(view.bytes, begin, end);
    if begin < 0 || end < begin || bounds.first < 0 || bounds.last < 0 { return .err(Error.Range); }
    return Str::<@a> { bytes: view.bytes[bounds.first..bounds.last]^ };
}

// Zero-allocation lazy line iterator yielding borrowed `Str<@a>` views.
pub struct Lines<@a> { bytes: [u8]^a, pos: i64, }

pub fn str_lines<@a>(view: Str<@a>) -> Lines<@a> {
    return Lines::<@a> { bytes: view.bytes, pos: 0 };
}

pub fn lines_iter<@a>(value: String^a) -> Lines<@a> {
    return Lines::<@a> { bytes: value.data.as_slice(), pos: 0 };
}

impl<@a> iter.Iterator for Lines<@a> {
    type Item = Str<@a>;
    fn next(self: Self~) -> Option<Str<@a>> {
        if self.pos >= self.bytes.len() {
            return Option::<Str<@a>>.None();
        }
        let start = self.pos;
        var at = start;
        while at < self.bytes.len() && self.bytes[at] != 10u8 { at += 1; }
        var line_end = at;
        if at < self.bytes.len() && line_end > start && self.bytes[line_end - 1] == 13u8 {
            line_end -= 1;
        }
        if at < self.bytes.len() {
            self.pos = at + 1;
        } else {
            self.pos = self.bytes.len();
        }
        return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[start..line_end]^ });
    }
}

// Zero-allocation lazy split iterator yielding borrowed `Str<@a>` views.
pub struct Split<@a, @p> {
    bytes: [u8]^a,
    sep: [u8]^p,
    pos: i64,
    done: bool,
    empty_stage: i32,
}

pub fn str_split<@a, @p>(view: Str<@a>, sep: Str<@p>) -> Split<@a, @p> {
    return Split::<@a, @p> { bytes: view.bytes, sep: sep.bytes, pos: 0, done: false, empty_stage: 0 };
}

pub fn str_split_bytes<@a, @p>(view: Str<@a>, sep: [u8]^p) -> Split<@a, @p>!Error {
    if !utf8.is_valid(sep) { return .err(Error.InvalidUtf8); }
    return Split::<@a, @p> { bytes: view.bytes, sep: sep, pos: 0, done: false, empty_stage: 0 };
}

pub fn split_iter<@a, @p>(value: String^a, sep: Str<@p>) -> Split<@a, @p> {
    return Split::<@a, @p> { bytes: value.data.as_slice(), sep: sep.bytes, pos: 0, done: false, empty_stage: 0 };
}

impl<@a, @p> iter.Iterator for Split<@a, @p> {
    type Item = Str<@a>;
    fn next(self: Self~) -> Option<Str<@a>> {
        if self.done {
            return Option::<Str<@a>>.None();
        }
        if self.sep.len() == 0 {
            if self.empty_stage == 0 {
                self.empty_stage = 1;
                return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[0..0]^ });
            }
            if self.pos < self.bytes.len() {
                let start = self.pos;
                let next_pos = next_trusted(self.bytes, start);
                self.pos = next_pos;
                return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[start..next_pos]^ });
            }
            self.done = true;
            return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[self.pos..self.pos]^ });
        }
        let found = find_bytes_from(self.bytes, self.pos, self.sep);
        if found >= 0 {
            let start = self.pos;
            self.pos = found + self.sep.len();
            return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[start..found]^ });
        }
        let start = self.pos;
        self.pos = self.bytes.len();
        self.done = true;
        return Option::<Str<@a>>.Some(Str::<@a> { bytes: self.bytes[start..self.bytes.len()]^ });
    }
}

// Zero-allocation Unicode scalar iterator over borrowed UTF-8 text.
pub struct Scalars<@a> { bytes: [u8]^a, pos: i64, }

pub fn str_scalars<@a>(view: Str<@a>) -> Scalars<@a> {
    return Scalars::<@a> { bytes: view.bytes, pos: 0 };
}

pub fn scalars<@a>(value: String^a) -> Scalars<@a> {
    return Scalars::<@a> { bytes: value.data.as_slice(), pos: 0 };
}

impl<@a> iter.Iterator for Scalars<@a> {
    type Item = i32;
    fn next(self: Self~) -> Option<i32> {
        if self.pos >= self.bytes.len() {
            return Option::<i32>.None();
        }
        let decoded = utf8.decode(self.bytes, self.pos);
        if decoded.status != 1 {
            self.pos = self.bytes.len();
            return Option::<i32>.None();
        }
        self.pos = decoded.next;
        return Option::<i32>.Some(decoded.value);
    }
}

// Trims leading/trailing ASCII whitespace (' ', '\t', '\r', '\n').
pub fn trim_start(value: String^, byte_limit: i64) -> String!Error {
    let trimmed = str_trim_start(as_str(value));
    return from_trusted_utf8(trimmed.bytes, byte_limit);
}

pub fn trim_end(value: String^, byte_limit: i64) -> String!Error {
    let trimmed = str_trim_end(as_str(value));
    return from_trusted_utf8(trimmed.bytes, byte_limit);
}

pub fn trim(value: String^, byte_limit: i64) -> String!Error {
    let trimmed = str_trim(as_str(value));
    return from_trusted_utf8(trimmed.bytes, byte_limit);
}

// Splits value on non-overlapping occurrences of UTF-8 separator sep.
// An empty separator splits around every Unicode scalar (including leading and
// trailing empty parts). byte_limit bounds the total emitted payload bytes.
pub fn split(value: String^, sep: [u8]^, byte_limit: i64) -> Vec<String>!Error {
    if !utf8.is_valid(sep) { return .err(Error.InvalidUtf8); }
    if byte_limit < 0 { return .err(Error.Capacity); }
    var out: Vec<String> = Vec.new();
    let view = value.data.as_slice();
    var remaining = byte_limit;
    if sep.len() == 0 {
        push_part(out~, empty())!;
        var at: i64 = 0;
        while at < view.len() {
            let next_pos = next_trusted(view, at);
            let part = from_trusted_utf8(view[at..next_pos]^, remaining)!;
            remaining -= next_pos - at;
            push_part(out~, part)!;
            at = next_pos;
        }
        push_part(out~, empty())!;
        return out;
    }
    var seg_start: i64 = 0;
    while true {
        let found = find_bytes_from(view, seg_start, sep);
        if found >= 0 {
            let part = from_trusted_utf8(view[seg_start..found]^, remaining)!;
            remaining -= found - seg_start;
            push_part(out~, part)!;
            seg_start = found + sep.len();
        } else {
            break;
        }
    }
    let tail = from_trusted_utf8(view[seg_start..view.len()]^, remaining)!;
    push_part(out~, tail)!;
    return out;
}

// Splits value into lines terminated by '\n' or "\r\n", omitting a trailing
// empty line after a final line terminator (matching Rust str::lines).
pub fn lines(value: String^, byte_limit: i64) -> Vec<String>!Error {
    if byte_limit < 0 { return .err(Error.Capacity); }
    var out: Vec<String> = Vec.new();
    var remaining = byte_limit;
    for line in lines_iter(value) {
        let part = from_trusted_utf8(line.bytes, remaining)!;
        remaining -= line.bytes.len();
        push_part(out~, part)!;
    }
    return out;
}

// Replaces all non-overlapping occurrences of UTF-8 pattern `from` with `to`.
// An empty `from` inserts `to` before each Unicode scalar and at the end.
pub fn replace_all(value: String^, from: [u8]^, to: [u8]^, byte_limit: i64) -> String!Error {
    if !utf8.is_valid(from) { return .err(Error.InvalidUtf8); }
    if !utf8.is_valid(to) { return .err(Error.InvalidUtf8); }
    if byte_limit < 0 { return .err(Error.Capacity); }
    let view = value.data.as_slice();
    var out: Vec<u8> = Vec.new();
    if from.len() == 0 {
        append_bytes_bounded(out~, to, byte_limit)!;
        var at: i64 = 0;
        while at < view.len() {
            let next_pos = next_trusted(view, at);
            append_bytes_bounded(out~, view[at..next_pos]^, byte_limit)!;
            append_bytes_bounded(out~, to, byte_limit)!;
            at = next_pos;
        }
        return String { data: out };
    }
    var seg_start: i64 = 0;
    while true {
        let found = find_bytes_from(view, seg_start, from);
        if found >= 0 {
            if found > seg_start {
                append_bytes_bounded(out~, view[seg_start..found]^, byte_limit)!;
            }
            append_bytes_bounded(out~, to, byte_limit)!;
            seg_start = found + from.len();
        } else {
            break;
        }
    }
    if seg_start < view.len() {
        append_bytes_bounded(out~, view[seg_start..view.len()]^, byte_limit)!;
    }
    return String { data: out };
}
