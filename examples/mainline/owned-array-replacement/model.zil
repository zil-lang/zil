extern "C" fn putchar(value:i32)->i32;
pub enum Fault { Memory, Invalid, }
pub struct Ticket { pub code:i32, }
impl Drop for Ticket { fn drop(self~) { unsafe { putchar(self.code); } } }
pub struct Item { ticket:Ticket, data:Vec<u8>, pub code:i32, }
pub fn make(code:i32, fail:bool)->Item!Fault {
    let ticket=Ticket{code:code};
    let data=Vec.new();
    if !data.reserve(1)||!data.push(u8(code)) { return .err(Fault.Memory); }
    if fail { return .err(Fault.Invalid); }
    return Item{ticket:ticket,data:data,code:code};
}
pub fn lossy(code:i32)->Item {
    let data=Vec.new();
    data.reserve(1);
    data.push(u8(code));
    return Item{ticket:Ticket{code:code},data:data,code:code};
}
