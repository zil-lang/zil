import config;
import io;

enum Failure { Allocation, }
struct Marker { code: i32, }
impl Drop for Marker { fn drop(self~) { io.emit(self.code); } }

#if (config.compact()) {
    fn capacity() -> i64 { return 2; }
} else {
    fn capacity() -> i64 { return 4; }
}

fn drive(input: i32) -> i32!Failure {
    let outer = Marker { code: 90 };
    #if (config.compact()) {
        let branch = Marker { code: 97 };
        let data = Vec.new();
        if !data.reserve(2) { return Failure.Allocation; }
        io.emit(65);
    } else {
        let branch = Marker { code: 98 };
        let data = Vec.new();
        if !data.reserve(4) { return Failure.Allocation; }
        io.emit(66);
    }
    if input == 48 {
        io.emit(input);
        return 0;
    }
    let after = Marker { code: 121 };
    if !data.push(u8(input)) { return 8; }
    io.emit(input);
    if input == 49 { return 0; }
    if !data.reserve(capacity() + 3) { return Failure.Allocation; }
    io.emit(71);
    if input == 50 { return 2; }
    #if (config.compact()) {
        let extra = Vec.new();
        if !extra.reserve(1) { return Failure.Allocation; }
        let extra_capacity: i64 = 1;
    } else {
        let extra = Vec.new();
        if !extra.reserve(3) { return Failure.Allocation; }
        let extra_capacity: i64 = 3;
    }
    io.emit(69);
    if data.len() != 1 || extra.capacity() != extra_capacity { return 8; }
    return 0;
}

fn main() -> i32!Failure {
    let input = io.read();
    if input < 48 || input > 51 { return 9; }
    let frame = Marker { code: 82 };
    return drive(input)!;
}
