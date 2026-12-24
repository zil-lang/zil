import helpers;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { helpers.emit(self.code); } }
pub fn make() -> #Fn~([u8]~, i32~) -> i32 {
    let ticket = Ticket { code: 72 };
    let history = Vec.new();
    return move (window: [u8]~, counter: i32~) => {
        ticket.code;
        if !history.reserve(history.len() + 1) { return -1; }
        if !history.push(u8(counter.*)) { return -2; }
        window[0] = u8(counter.*);
        counter.* += 1;
        return i32(history.len());
    };
}
