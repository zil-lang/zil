// Bounded language consumer; no platform UI or dynamic callback container.
extern "C" fn putchar(value: i32) -> i32;

pub enum Fault { Memory, Invalid, }
pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub code: i32, }

pub fn ticket(code: i32) -> Ticket => Ticket { code: code };

pub fn make(code: i32, fail: bool) -> Item!Fault {
    let tag = Ticket { code: code };
    let data = Vec.new();
    if !data.reserve(1) || !data.push(u8(code)) { return .err(Fault.Memory); }
    if fail { return .err(Fault.Invalid); }
    return Item { ticket: tag, data: data, code: code };
}

pub fn relay(value: Item!Fault) -> Item!Fault { return value; }

pub fn owned_error(code: i32) -> i32!Item {
    let data = Vec.new();
    data.reserve(1);
    data.push(u8(code));
    return .err(Item { ticket: Ticket { code: code }, data: data, code: code });
}
