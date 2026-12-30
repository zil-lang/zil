struct Token { code: i32, }
impl Drop for Token { fn drop(self~) {} }
struct Owner { token: Token, }
impl Drop for Owner { fn drop(self~) {} }
fn bad(value: Owner) -> Owner {
    return Owner { ...value };
}
