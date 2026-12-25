import io;
struct Ticket{code:i32,}
impl Drop for Ticket{fn drop(self~) {io.emit(self.code);}}

pub fn make(seed:i64,code:i32,stop:i64)->#Fn~(i64)->i64!bool{
    let ticket=Ticket{code:code};
    var total=seed;
    return move (delta:i64)->i64!bool=>{
        let observed=ticket.code;
        total+=delta;
        if delta==stop{return .err(true);}
        return total;
    };
}
