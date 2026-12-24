extern "C" fn putchar(value: i32) -> i32;
pub struct Ticket { pub value: i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(46); } } }
impl Ticket {
    pub fn read(self: Self) -> i32 => .value;
    pub fn take(self: Self) -> i32 => .value;
}
pub fn make(value: i32) -> Ticket => Ticket { value: value };
