extern "C" fn putchar(code:i32)->i32;
struct Token { code:i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
fn make(code:i32)->Token { return Token{code}; }
fn consume(token:Token) {}
fn forward(token:Token)->Token {
    let identity = (value:i32) => value;
    identity(0);
    return token;
}
fn main()->i32 {
    let token = make(65);
    let unrelated = (value:i64) => value + 1;
    let moved = forward(token);
    if unrelated(40) == 41 { consume(moved); return 0; }
    return 1;
}
