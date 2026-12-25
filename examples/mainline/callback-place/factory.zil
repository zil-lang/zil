import model;
struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { model.emit(self.code); } }

pub fn make() -> #Fn~(model.Counter~) -> i32 {
    let ticket = Ticket { code: 90 };
    let log = Vec.new();
    return move (value: model.Counter~) => {
        ticket.code;
        if !log.reserve(log.len() + 1) { return 1; }
        if !log.push(0u8) { return 1; }
        value.code += 1;
        model.emit(value.code);
        return 0;
    };
}
