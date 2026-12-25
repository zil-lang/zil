extern "C" fn putchar(value: i32) -> i32;

pub enum Fault { Memory, Prepare, }
pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub code: i32, }

pub struct Controller { pub count: i32, }
pub trait Read { fn read(self: Self^) -> i32; }
impl Read for Controller { fn read() -> i32 => .count; }

pub fn item(code: i32) -> Item {
    return Item { ticket: Ticket { code: code }, data: Vec.new(), code: code };
}
pub fn prepare(code: i32, fail: bool) -> Item!Fault {
    let tag = Ticket { code: code };
    let data = Vec.new();
    if !data.reserve(1) || !data.push(u8(code)) { return .err(Fault.Memory); }
    if fail { return .err(Fault.Prepare); }
    return Item { ticket: tag, data: data, code: code };
}
