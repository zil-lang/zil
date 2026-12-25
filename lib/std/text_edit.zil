import std.utf8;

// code: 0 success; 1 malformed source; 2 malformed insertion; 3 scalar range;
// 4 byte limit/overflow; 5 allocation failure; 6 primitive contract violation.
// A failed result owns an empty buffer. The input is never mutated.
pub struct Edit { value: Vec<u8>, pub code: i32, pub source_error: i64, pub insert_error: i64, }

fn failure(code: i32, source_error: i64, insert_error: i64) -> Edit {
    return Edit { value: Vec.new(), code: code, source_error: source_error, insert_error: insert_error };
}

pub fn replace(source: [u8]^, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> Edit {
    let bounds = utf8.locate(source, begin, end);
    if bounds.error >= 0 { return failure(1, bounds.error, -1); }
    let inserted = utf8.locate(insertion, 0, 0);
    if inserted.error >= 0 { return failure(2, -1, inserted.error); }
    if begin < 0 || end < begin || bounds.first < 0 || bounds.last < 0 { return failure(3, -1, -1); }
    let kept = source.len() - (bounds.last - bounds.first);
    if insertion.len() > 9223372036854775807 - kept { return failure(4, -1, -1); }
    let length = kept + insertion.len();
    if byte_limit < 0 || length > byte_limit { return failure(4, -1, -1); }
    var value: Vec<u8> = Vec.new();
    if !value.reserve(length) { return failure(5, -1, -1); }
    var at: i64 = 0;
    while at < bounds.first {
        value.try_push(source[at]) match {
            .ok(_) => {},
            .err(_) => { return failure(6, -1, -1); }
        };
        at += 1;
    }
    at = 0;
    while at < insertion.len() {
        value.try_push(insertion[at]) match {
            .ok(_) => {},
            .err(_) => { return failure(6, -1, -1); }
        };
        at += 1;
    }
    at = bounds.last;
    while at < source.len() {
        value.try_push(source[at]) match {
            .ok(_) => {},
            .err(_) => { return failure(6, -1, -1); }
        };
        at += 1;
    }
    return Edit { value: value, code: 0, source_error: -1, insert_error: -1 };
}

// Consume the result struct and transfer its owned byte buffer.
pub fn take(answer: Edit) -> Vec<u8> {
    return answer.value;
}

// In-place editor: the borrowed insertion must not alias value's storage.
// Errors 1..5 leave value's bytes, length, capacity and ownership unchanged.
pub struct Status { pub code: i32, pub source_error: i64, pub insert_error: i64, }

fn status(code: i32, source_error: i64, insert_error: i64) -> Status {
    return Status { code: code, source_error: source_error, insert_error: insert_error };
}

// Both intervals lie in the initialized prefix. Direction is the same as
// memmove: right-to-left for growth, left-to-right for shrinkage.
fn rewrite(data: [u8]~, first: i64, last: i64, old_length: i64, insertion: [u8]^) {
    let delta = insertion.len() - (last - first);
    if delta > 0 {
        var at = old_length;
        while at > last { at -= 1; data[at + delta] = data[at]; }
    } else if delta < 0 {
        var at = last;
        while at < old_length { data[at + delta] = data[at]; at += 1; }
    }
    var at: i64 = 0;
    while at < insertion.len() { data[first + at] = insertion[at]; at += 1; }
}

pub fn replace_in_place(value: Vec<u8>~, begin: i64, end: i64, insertion: [u8]^, byte_limit: i64) -> Status {
    let old_length = value.len();
    let bounds = utf8.locate(value.as_slice(), begin, end);
    if bounds.error >= 0 { return status(1, bounds.error, -1); }
    let inserted = utf8.locate(insertion, 0, 0);
    if inserted.error >= 0 { return status(2, -1, inserted.error); }
    if begin < 0 || end < begin || bounds.first < 0 || bounds.last < 0 { return status(3, -1, -1); }
    let kept = old_length - (bounds.last - bounds.first);
    if insertion.len() > 9223372036854775807 - kept { return status(4, -1, -1); }
    let length = kept + insertion.len();
    if byte_limit < 0 || length > byte_limit { return status(4, -1, -1); }
    if length > old_length {
        if !value.reserve(length) { return status(5, -1, -1); }
        // Reserve established capacity >= length. Push cannot fail and writes
        // each new byte before publishing it in the initialized prefix.
        var at = old_length;
        while at < length { value.push(0u8); at += 1; }
    }
    rewrite(value.as_mut_slice(), bounds.first, bounds.last, old_length, insertion);
    // The mutable window ends at the helper return, before header mutation.
    if length < old_length { value.truncate(length); }
    return status(0, -1, -1);
}
