import io;
pub struct Token { code: i32, }
impl Drop for Token { fn drop(self~) { io.emit(self.code); } }
pub fn token(code: i32) -> Token {
    return Token { code: code };
}
