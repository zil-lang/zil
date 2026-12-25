import std.io;

fn main()->i32!io.Error {
    let input=io.stdin()!;
    let output=io.stdout()!;
    var buffer=io.empty_buffer();
    loop {
        let result=io.read_chunk(input^,buffer~)!;
        if result.eof {break;}
        io.write_all(output^,buffer[..result.count]^)!;
    }
    return 0;
}
