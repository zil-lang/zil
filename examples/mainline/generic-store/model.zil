extern "C" fn putchar(value: i32) -> i32;

pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }

pub struct Item { ticket: Ticket, pub value: i32, }
pub struct Other { ticket: Ticket, bytes: Vec<u8>, pub value: i64, }

pub fn item(code: i32) -> Item {
    return Item { ticket: Ticket { code: code }, value: code };
}

pub fn other(code: i32) -> Other!() {
    let bytes = Vec.new();
    if !bytes.reserve(1) { return .err(()); }
    if !bytes.push(u8(code)) { return .err(()); }
    return Other { ticket: Ticket { code: code }, bytes: bytes, value: i64(code) };
}

pub fn callback() -> #Fn~() -> i32 {
    let ticket = Ticket { code: 72 };
    var count = 0;
    return move () -> i32 => { count += 1; return count + ticket.code - 72; };
}
