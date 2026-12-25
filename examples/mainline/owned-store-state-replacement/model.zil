extern "C" fn putchar(value: i32) -> i32;

pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, data: Vec<u8>, pub code: i32, }

pub fn make(code: i32) -> Item!() {
    let ticket = Ticket { code: code };
    let data = Vec.new();
    if !data.reserve(1) || !data.push(u8(code)) { return .err(()); }
    return Item { ticket: ticket, data: data, code: code };
}

pub fn checked(item: Item) -> Item!() {
    if item.data.len() != 1 { return .err(()); }
    let bytes = item.data.as_slice();
    if bytes[0] != u8(item.code) { return .err(()); }
    return item;
}
