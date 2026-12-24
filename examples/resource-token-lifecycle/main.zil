extern "C" fn putchar(value: i32) -> i32;
struct Token { code: i32, }
impl Drop for Token {
    fn drop(self~) {
        unsafe { putchar(self.code); }
    }
}
fn make(code: i32) -> Token {
    return Token { code };
}
fn take(token: Token) -> i32 {
    return token.code;
}
fn forward(token: Token) -> Token {
    return token;
}
fn read(token: Token^) -> i32 { return token.code; }
fn main() -> i32 {
    var z = make(65);
    let alias = z~;
    alias.code = 66;
    let a = make(67);
    read(alias);
    take(a);
    let moved = forward(z);
    return read(moved^) - 66;
}
