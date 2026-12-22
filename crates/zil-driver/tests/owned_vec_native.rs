//! End-to-end dual-backend native & safety tests for first-class owned `Vec<T>`
//! (`push`/`try_push`/`pop`/`reserve`/`truncate`/`clear`/`at`/`at_mut`/
//! `as_slice`/`as_mut_slice`, direct `v[i]` indexing, element `Drop`, and borrow checking).

mod contract_semantics_support;

use contract_semantics_support::{
    build_and_run_dual_with_c, check_rejected, temp_dir, write_source,
};
use zil_base::ResultCategory;

#[test]
fn vec_basic_ops_growth_and_indexing_execute_natively() {
    let dir = temp_dir("owned-vec-basic-ops");
    let src = r#"
fn push_many(v: Vec<i64>~, count: i64) {
    var i: i64 = 0
    while i < count {
        v.push(i * 3)
        i = i + 1
    }
}

fn sum_slice(s: [i64]^) -> i64 {
    var total: i64 = 0
    var i: usize = 0
    while i < usize(s.len()) {
        total = total + s[i]
        i = i + 1
    }
    return total
}

pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new()
    if !xs.is_empty() { return 1 }
    if xs.len() != 0 { return 2 }
    if xs.capacity() != 0 { return 3 }

    // Push past initial capacity (8 -> 16 -> 32) via `&mut Vec<i64>` helper.
    push_many(xs~, 20)
    if xs.is_empty() { return 4 }
    if xs.len() != 20 { return 5 }
    if xs.capacity() < 20 { return 6 }

    // Direct indexing read/write and `at`/`at_mut`.
    if xs[0] != 0 || xs[19] != 57 { return 7 }
    xs[1] = 100
    let p: i64~ = xs.at_mut(2)
    p.* = 200
    if xs.at(1).* != 100 || xs.at(2).* != 200 { return 8 }

    // Slice views (shared & exclusive).
    if true {
        let ms: [i64]~ = xs.as_mut_slice()
        ms[0] = 7
    }
    let s: [i64]^ = xs.as_slice()
    if s.len() != 20 { return 9 }
    if s[0] != 7 || s[1] != 100 || s[2] != 200 { return 10 }
    let total_before = sum_slice(s)
    if total_before != 868 { return 11 }

    // `pop()` returns `Option<T>`.
    xs.pop() match {
        Option.Some(v) => {
            if v != 57 { return 12 }
        }
        Option.None() => { return 13 }
    }
    if xs.len() != 19 { return 14 }

    // `truncate()` and `try_push()` within reserved capacity.
    if !xs.truncate(3) { return 15 }
    if xs.len() != 3 { return 16 }
    if xs.truncate(99) { return 17 }
    if !xs.reserve(32) { return 18 }
    if xs.capacity() < 32 { return 19 }
    xs.try_push(500) match {
        .ok(_) => {}
        .err(_) => { return 20 }
    }
    if xs.len() != 4 || xs[3] != 500 { return 21 }

    // `clear()` resets len to 0 and subsequent `pop()` is `None`.
    xs.clear()
    if !xs.is_empty() { return 22 }
    xs.pop() match {
        Option.None() => {}
        Option.Some(_) => { return 23 }
    }

    // `try_push()` on zero-capacity Vec returns `.err(val)`.
    var empty: Vec<i64> = Vec.new()
    empty.try_push(42) match {
        .ok(_) => { return 24 }
        .err(returned) => {
            if returned != 42 { return 25 }
        }
    }
    return 0
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_nested_and_element_drop_execute_natively() {
    let dir = temp_dir("owned-vec-drop");
    let src = r#"
pub struct Tracker {
    pub counter: i64~&,
    pub weight: i64,
}

impl Drop for Tracker {
    fn drop(self: Self~) {
        unsafe {
            self.counter.* = self.counter.* + self.weight
        }
    }
}

pub fn main() -> i32 {
    var dropped: i64 = 0
    let ptr: i64~& = dropped.~&

    // 1. Scope exit, pop (no double drop), truncate (drops tail), clear (drops rest).
    if true {
        var v: Vec<Tracker> = Vec.new()
        v.push(Tracker { counter: ptr, weight: 1 })
        v.push(Tracker { counter: ptr, weight: 10 })
        v.push(Tracker { counter: ptr, weight: 100 })
        v.push(Tracker { counter: ptr, weight: 1000 })

        // Pop removes ownership without running Drop inside Vec; dropping `popped` runs Drop once.
        v.pop() match {
            Option.Some(popped) => {
                if dropped != 0 { return 1 }
                if popped.weight != 1000 { return 2 }
            }
            Option.None() => { return 3 }
        }
        if dropped != 1000 { return 4 }

        // Truncate from 3 -> 1 drops weights 10 and 100.
        if !v.truncate(1) { return 5 }
        if dropped != 1110 { return 6 }
    }
    // Scope exit drops remaining weight 1.
    if dropped != 1111 { return 7 }

    // 2. Nested `Vec<Vec<i64>>` and plain `struct` owning `Vec<u8>` (zero legacy keywords).
    var matrix: Vec<Vec<i64>> = Vec.new()
    var r0: Vec<i64> = Vec.new()
    r0.push(11)
    r0.push(22)
    var r1: Vec<i64> = Vec.new()
    r1.push(33)
    matrix.push(r0)
    matrix.push(r1)
    if matrix.len() != 2 { return 8 }
    if matrix[0].len() != 2 || matrix[0][1] != 22 { return 9 }
    if matrix[1][0] != 33 { return 10 }
    return 0
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_inside_plain_struct_and_generic_fn_execute_natively() {
    let dir = temp_dir("owned-vec-plain-struct");
    let src = r#"
pub struct ByteBuf {
    pub bytes: Vec<u8>,
}

fn push_ascii(b: ByteBuf~, ch: u8) {
    b.bytes.push(ch)
}

fn vec_len_generic<T>(v: Vec<T>^) -> i64 {
    return v.len()
}

fn make_buf() -> ByteBuf {
    var b = ByteBuf { bytes: Vec.new() }
    push_ascii(b~, 65)
    push_ascii(b~, 66)
    push_ascii(b~, 67)
    return b
}

pub fn main() -> i32 {
    let b = make_buf()
    if vec_len_generic(b.bytes^) != 3 { return 1 }
    if b.bytes[0] != 65 || b.bytes[1] != 66 || b.bytes[2] != 67 { return 2 }
    return 0
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn vec_rejects_mutation_while_borrowed() {
    let dir = temp_dir("owned-vec-borrow-conflict");
    let at_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new()
    xs.push(10)
    let r: i64^ = xs.at(0)
    xs.push(20)
    return i32(r.*)
}
"#;
    check_rejected(
        &dir,
        "at_conflict.zil",
        at_src,
        ResultCategory::SafeReject,
        "",
    );

    let slice_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new()
    xs.push(10)
    let s: [i64]^ = xs.as_slice()
    xs.push(20)
    return i32(s[0])
}
"#;
    check_rejected(
        &dir,
        "slice_conflict.zil",
        slice_src,
        ResultCategory::SafeReject,
        "",
    );

    let index_src = r#"
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new()
    xs.push(10)
    let r: i64^ = xs[0]^
    xs.push(20)
    return i32(r.*)
}
"#;
    check_rejected(
        &dir,
        "index_conflict.zil",
        index_src,
        ResultCategory::SafeReject,
        "",
    );
}

#[test]
fn vec_rejects_mut_method_on_shared_ref_and_move_out_of_index() {
    let dir = temp_dir("owned-vec-negatives");
    let shared_mut = r#"
fn bad(v: Vec<i64>^) {
    v.push(1)
}
pub fn main() -> i32 {
    var xs: Vec<i64> = Vec.new()
    bad(xs^)
    return 0
}
"#;
    check_rejected(
        &dir,
        "shared_mut.zil",
        shared_mut,
        ResultCategory::SafeReject,
        "",
    );

    let move_index = r#"
pub fn main() -> i32 {
    var m: Vec<Vec<i64>> = Vec.new()
    m.push(Vec.new())
    let stolen: Vec<i64> = m[0]
    return i32(stolen.len())
}
"#;
    check_rejected(
        &dir,
        "move_index.zil",
        move_index,
        ResultCategory::SafeReject,
        "",
    );
}

#[test]
fn vec_rejects_linear_element() {
    let dir = temp_dir("owned-vec-linear-reject");
    let src = r#"
pub struct Ticket {
    pub id: i64,
}

impl Linear for Ticket {
    fn abandon(self) {}
}

pub fn main() -> i32 {
    var v: Vec<Ticket> = Vec.new()
    v.push(Ticket { id: 1 })
    return 0
}
"#;
    check_rejected(&dir, "linear_vec.zil", src, ResultCategory::SafeReject, "");
}
