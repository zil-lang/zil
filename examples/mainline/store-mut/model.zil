extern "C" fn putchar(value: i32) -> i32;

pub enum Fault { Memory, Invalid, }
pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Metadata { pub code: i32, pub coordinates: [i32; 2], }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub metadata: Metadata, }

pub fn make(code: i32) -> Item!Fault {
    let ticket = Ticket { code: code };
    let data = Vec.new();
    if !data.reserve(1) || !data.push(u8(code)) { return .err(Fault.Memory); }
    return Item {
        ticket: ticket,
        data: data,
        metadata: Metadata { code: code, coordinates: [code, code + 1] }
    };
}

pub fn emit(code: i32) { unsafe { putchar(code); } }
