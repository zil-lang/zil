import io;
import events;

struct Token { code: i32, count: i32, }
impl Drop for Token { fn drop(self~) { io.emit(self.code); } }
fn consume(token: Token) -> i32 { return token.count; }

pub fn reader(seed: i32) -> #Fn^() -> i32 {
    let token = Token { code: 66, count: seed };
    return move () => token.count;
}

pub fn counter(seed: i32) -> #Fn~(i32) -> i32 {
    // F is destroyed when the factory returns; A remains in the returned value.
    let temporary = Token { code: 70, count: 0 };
    var token = Token { code: 65, count: seed };
    return move (delta) => { token.count += delta; return token.count; };
}

pub fn once(seed: i32) -> #Fn() -> i32 {
    let first = Token { code: 67, count: seed };
    let second = Token { code: 68, count: 0 };
    return move () => { let result = consume(first); return result + second.count; };
}

pub fn fallible(stop: i32) -> #Fn~() -> i32!events.Fault {
    var token = Token { code: 69, count: 0 };
    return move () => {
        token.count += 1;
        io.number(token.count);
        if token.count == stop { return .err(events.Fault.Stop(stop)); }
        return token.count;
    };
}

pub fn snapshot(seed: i32) -> #Fn^(i32) -> i32 {
    return move (value) => seed + value;
}
