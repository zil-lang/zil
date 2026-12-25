import helpers;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { helpers.emit(self.code); } }

// Only the owned log and ticket survive a call. The explicit slice never
// becomes a capture, a retained field, or the result.
pub fn make() -> #Fn~([u8]~) -> i32 {
    let ticket = Ticket { code: 72 };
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
        return i32(log.len());
    };
}
