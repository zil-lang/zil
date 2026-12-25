import helpers;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { helpers.emit(self.code); } }

pub fn make() -> #Fn~([u8]~) -> i32 {
    let ticket = Ticket { code: 90 };
    var log: Vec<u8> = Vec.new();
    return move (values: [u8]~) => {
        ticket.code;
        let next_cap = log.len() + 1;
        if !log.reserve(next_cap) { return -1; }
        log.push(values[0]);
        var at: i64 = 0;
        while at < values.len() {
            values[at] += 1u8;
            at += 1;
        }
        return i32(log.len());
    };
}
