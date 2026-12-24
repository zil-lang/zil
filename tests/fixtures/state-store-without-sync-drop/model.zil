extern "C" fn putchar(value: i32) -> i32;

pub struct Ticket { pub code: i32, }
impl Linear for Ticket { fn abandon(self) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub code: i32, }
pub fn item(code: i32) -> Item {
    return Item { ticket: Ticket { code: code }, data: Vec.new(), code: code };
}

pub struct Controller { pub count: i32, }
pub trait Read { fn read(self: Self^) -> i32; }
impl Read for Controller { fn read(self: Self^) -> i32 => self.count; }
