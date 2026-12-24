import io;

pub struct Token { pub code: i32, }
impl Drop for Token {
    fn drop(self~) { io.emit(self.code); }
}
pub fn make(code: i32) -> Token {
    return Token { code };
}
pub fn read(token: Token) -> i32 { return token.code; }
pub fn accept(token: Token, amount: i32) -> i32 {
    io.emit(88);
    return token.code + amount;
}
