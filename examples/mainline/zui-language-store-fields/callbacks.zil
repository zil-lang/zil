import model;

pub fn make(code: i32) -> #Fn~() -> i32 {
    let ticket = model.Ticket { code: code };
    var count = 0;
    return move () -> i32 => {
        count += 1;
        return count + ticket.code - code;
    };
}
