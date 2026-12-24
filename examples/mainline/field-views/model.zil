extern "C" fn putchar(value: i32) -> i32;

pub struct Ticket { pub code: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket: Ticket, pub code: i32, }

pub fn item(code: i32) -> Item => Item { ticket: Ticket { code: code }, code: code };
pub fn empty() -> Vec<Item> { return Vec.new(); }
