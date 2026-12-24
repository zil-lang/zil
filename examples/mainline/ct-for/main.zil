import config;
import io;

enum Failure { Allocation, }
struct Marker { code: i32, }
impl Drop for Marker { fn drop(self~) { io.emit(self.code); } }

fn drive(input: i32) -> i32!Failure {
    #for (i in 0..config.rounds()) {
        let marker = Marker { code: 65 + i };
        let buffer = Vec.new();
        if !buffer.reserve(i64(i + 1)) { return Failure.Allocation; }
        if buffer.capacity() < i64(i + 1) { return 9; }
        io.emit(97 + i);
        if input == 48 + i { return i; }
    }
    io.emit(90);
    return 0;
}

fn main() -> i32!Failure {
    let input = io.read();
    if input < 48 || input > 51 { return 9; }
    let frame = Marker { code: 82 };
    return drive(input)!;
}
