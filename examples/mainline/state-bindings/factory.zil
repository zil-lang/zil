import portable;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { portable.emit(self.code); } }

pub fn active(label: i32) -> #Fn~([u8]~) -> i32 {
    let ticket = Ticket { code: label + 32 };
    let log = Vec.new();
    return move (values: [u8]~) => {
        ticket.code;
        if !log.reserve(log.len() + 1) { return -1; }
        if !log.push(values[0]) { return -2; }
        var at: i64 = 0;
        while at < values.len() {
            values[at] += 1u8;
            at += 1;
        }
        portable.emit(ticket.code - 32);
        return i32(log.len());
    };
}

pub fn once(label: i32) -> #Fn^() -> i32 {
    let ticket = Ticket { code: label + 32 };
    return move () => {
        portable.emit(ticket.code - 32);
        return 1;
    };
}
