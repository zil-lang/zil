import io;

pub struct Token { code: Cell<i32>, }

impl Drop for Token {
    fn drop(self~) { io.emit(self.code.get()); }
}

pub fn make(code: i32) -> Token {
    return Token { code: Cell.new(code) };
}

pub fn relay(token: Token) -> Token {
    return token;
}

pub fn bump(token: Token^, amount: i32) {
    token.code.set(token.code.get() + amount);
}

pub fn read(token: Token^) -> i32 { return token.code.get(); }

pub fn consume(token: Token, amount: i32) -> i32 {
    bump(token^, amount);
    return token.code.get();
}
