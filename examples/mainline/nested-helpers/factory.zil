import helpers;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { helpers.emit(self.code); } }

pub fn snapshot(value: u8) -> #Fn^() -> [u8]^ {
    let ticket = Ticket { code: 90 };
    let bytes = Vec.new();
    bytes.reserve(1);
    bytes.push(value);
    return move () => { ticket.code; return bytes.as_slice(); };
}

pub fn grow() -> #Fn~(u8) -> [u8]^ {
    let ticket = Ticket { code: 72 };
    let bytes = Vec.new();
    return move (value) => {
        ticket.code;
        bytes.reserve(bytes.len() + 1);
        bytes.push(value);
        return bytes.as_slice();
    };
}
