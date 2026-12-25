import std.io;
import std.string;
import std.int;

// A bounded byte stream becomes one checked UTF-8 String before searching.
fn read_input()->Vec<u8>!io.Error {
    let input=io.stdin()!;
    return io.read_to_end(input^,4096);
}

fn occurrences(text:string.String^)->i64!string.Error {
    var count:i64=0;
    var start:i64=0;
    loop {
        let position=string.find_from(text,"猫",start)!;
        if position<0 {break;}
        count+=1;
        start=position+1;
    }
    return count;
}

fn emit_count(value:i64)->()!io.Error {
    let output=io.stdout()!;
    let decimal=int.format_i64(value);
    io.write_all(output^,decimal.bytes[..decimal.len]^)!;
    io.write_all(output^,"\n")!;
    return ();
}

fn main()->i32 {
    read_input() match {
        .err(_)=>{return 3;},
        .ok(raw)=>{
            string.from_utf8(raw.as_slice(),4096) match {
                .err(_)=>{return 2;},
                .ok(text)=>{
                    occurrences(text^) match {
                        .err(_)=>{return 5;},
                        .ok(count)=>{
                            emit_count(count) match {
                                .err(_)=>{return 6;},
                                .ok(())=>{return 0;}
                            }
                        }
                    }
                }
            }
        }
    };
}
