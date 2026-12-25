import buffer;
import sequence;
import io;

fn main() -> i32 {
    var input = buffer.create();
    var code = io.read_byte();
    while code >= 0 {
        if !buffer.append(input~, u8(code)) { return 2; }
        code = io.read_byte();
    }
    var ready = buffer.relay(input);
    sequence.uppercase(sequence.tail_mut(buffer.view_mut(ready~), 0));
    let output = sequence.tail(buffer.view(ready^), 0);
    var index: i64 = 0;
    while index < output.len() {
        io.write_byte(output[index]);
        index += 1;
    }
    return 0;
}
