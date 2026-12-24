import portable;

// Existing flat owning leaf shape and existing flat Package error payload.
pub struct Leaf {
    lead: u8,
    mark: portable.Marker,
    wide: i64,
    bytes: Vec<u8>,
    tail: u16,
}

pub fn make(code: i32, capacity: i64) -> Leaf!() {
    let mark = portable.Marker { code: code };
    let bytes = Vec.new();
    if !bytes.reserve(capacity) { portable.emit(70); return .err(()); }
    bytes.push(7u8);
    return Leaf {
        lead: 7u8, mark: mark, wide: i64(code) * i64(1000000000) + 17,
        bytes: bytes, tail: 513u16
    };
}

pub fn checked(owned: Leaf, data_code: i32, marker_code: i32, capacity: i64) -> Leaf {
    if (owned.lead != 7u8 || owned.tail != 513u16
        || owned.wide != i64(data_code) * i64(1000000000) + 17
        || owned.mark.code != marker_code
        || owned.bytes.len() != 1 || owned.bytes.capacity() != capacity) {
        portable.emit(33);
    }
    return owned;
}

pub fn refill_marker(owned: Leaf) -> Leaf {
    var current = owned;
    let prior = current.mark;
    current.mark = portable.Marker { code: 88 };
    portable.emit(116);
    // The independent old Marker A is dropped after t, before the caller
    // receives the now-complete Leaf. The ByteBuffer keeps its old owner.
    return current;
}
