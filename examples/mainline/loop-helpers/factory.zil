import helpers;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { helpers.emit(self.code); } }

pub fn make() -> #Fn~(i32~) -> i32 {
    let ticket = Ticket { code: 72 };
    let bytes = Vec.new();
    return move (value: i32~) => {
        ticket.code;
        if !bytes.reserve(bytes.len() + 1) { return -1; }
        if !bytes.push(u8(value.*)) { return -2; }
        value.* += 1;
        return i32(bytes.len());
    };
}
