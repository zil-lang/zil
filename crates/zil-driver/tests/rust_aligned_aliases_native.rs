//! End-to-end tests for Rust-aligned type/trait aliases (`Vec<T>`, `Box<dyn Trait>`,
//! `box_new`, `Send`/`Sync`) and slice projection (`store_view`, `store_view_mut`).

mod contract_semantics_support;

use contract_semantics_support::{
    build_and_run_dual_with_c, check_rejected, temp_dir, write_source,
};
use zil_base::ResultCategory;

#[test]
fn vec_store_view_and_store_view_mut_execute_natively() {
    let dir = temp_dir("rust-aliases-vec-store-view");
    let src = r#"
pub fn main() -> i32 {
    var xs: Store<i64> = store_new()
    if !store_reserve(xs, 4) { return 1 }
    store_push(xs, 10)
    store_push(xs, 20)
    store_push(xs, 12)
    if true {
        let s: [i64]~ = store_view_mut(xs)
        s[1] = s[1] + 5
    }
    let ro: [i64]^ = store_view(xs)
    let total = ro[0] + ro[1] + ro[2]
    if total == 47 { return 0 }
    return 2
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);
}

#[test]
fn store_view_rejects_concurrent_store_mutation() {
    let dir = temp_dir("rust-aliases-store-view-conflict");
    let src = r#"
pub fn main() -> i32 {
    var xs: Store<i64> = store_new()
    store_reserve(xs, 4)
    store_push(xs, 1)
    let ro: [i64]^ = store_view(xs)
    store_push(xs, 2)
    return i32(ro[0])
}
"#;
    check_rejected(
        &dir,
        "store_view_conflict.zil",
        src,
        ResultCategory::SafeReject,
        "",
    );
}

#[test]
fn box_dyn_and_user_box_shadowing_and_send_sync_bounds() {
    let dir = temp_dir("rust-aliases-box-dyn-send-sync");
    let src = r#"
pub trait Adder {
    fn add(self: Self^, x: i64) -> i64;
}

pub struct PlusTen {
    pub bias: i64
}

impl Adder for PlusTen {
    fn add(self: Self^, x: i64) -> i64 {
        return x + self.bias
    }
}

pub fn accept_send_sync<T: Send + Share>(v: T) -> T {
    return v
}

pub fn call_box(b: Box<dyn Adder>) -> i64 {
    return b.add(accept_send_sync(32))
}

pub fn main() -> i32 {
    match box_new::<dyn Adder>(PlusTen { bias: 10 }) {
        .ok(b) => {
            let v = call_box(b)
            if v == 42 { return 0 }
            return 1
        }
        .err(_) => { return 2 }
    }
}
"#;
    let entry = write_source(&dir, "main.zil", src);
    build_and_run_dual_with_c(&dir, &entry, &[]);

    // User-declared `struct Box<T>` must still shadow built-in `Box<dyn Trait>`.
    let shadow_dir = temp_dir("rust-aliases-user-box-shadow");
    let shadow_src = r#"
pub struct Box<T> {
    pub value: T
}

pub fn main() -> i32 {
    let b = Box { value: 7 }
    if b.value == 7 { return 0 }
    return 1
}
"#;
    let shadow_entry = write_source(&shadow_dir, "main.zil", shadow_src);
    build_and_run_dual_with_c(&shadow_dir, &shadow_entry, &[]);
}

#[test]
fn manual_impl_send_or_sync_is_rejected() {
    let dir = temp_dir("rust-aliases-manual-send-reject");
    let src = r#"
pub struct S { pub x: i64 }
impl Send for S {}
pub fn main() -> i32 { return 0 }
"#;
    check_rejected(&dir, "manual_send.zil", src, ResultCategory::SafeReject, "");
}
