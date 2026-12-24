import io;

pub struct Token { code: i32, }

impl Drop for Token {
    fn drop(self~) { io.emit(self.code); }
}

pub fn make(code: i32) -> Token {
    return Token { code };
}

pub fn relay(token: Token) -> Token {
    return token;
}

pub fn bump(token: Token~, amount: i32) {
    token.code = token.code + amount;
}

pub fn read(token: Token^) -> i32 { return token.code; }

pub fn consume(token: Token, amount: i32) -> i32 {
    var t = token;
    bump(t~, amount);
    return t.code;
}
