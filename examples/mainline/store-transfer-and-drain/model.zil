extern "C" fn putchar(value: i32) -> i32;

pub enum Fault { Memory, Invalid, }
pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub code: i32, }

pub fn make(code: i32) -> Item!Fault {
    let tag = Ticket { code: code };
    let data = Vec.new();
    if !data.reserve(1) || !data.push(u8(code)) { return .err(Fault.Memory); }
    return Item { ticket: tag, data: data, code: code };
}

pub fn checked_code(item: Item) -> i32!() {
    if item.data.len() != 1 { return .err(()); }
    let bytes = item.data.as_slice();
    if bytes[0] != u8(item.code) { return .err(()); }
    return item.code;
}

// This factory preserves an empty ByteBuffer when its own explicit reserve
// fails. Its complete result still has exactly one Ticket and buffer owner.
pub fn lossy(code: i32) -> Item {
    let tag = Ticket { code: code };
    let data = Vec.new();
    data.reserve(1);
    data.push(u8(code));
    return Item { ticket: tag, data: data, code: code };
}
