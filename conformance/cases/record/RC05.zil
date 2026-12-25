struct Token { code: i32, }
impl Drop for Token { fn drop(self~) {} }
struct Owner { token: Token, }
fn bad(value: Owner) -> Owner {
    return Owner { ...value };
}
