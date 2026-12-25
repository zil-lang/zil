
import std.float;
import std.io;
import std.buffered_io;
fn check(value:f64)->i32 {
    float.format_f64(value) match {
        .err(_)=>{return 1;},
        .ok(formatted)=>{
            float.parse_f64(formatted.bytes[..formatted.len]^) match {.err(_)=>{return 2;},.ok(parsed)=>{if parsed!=value{return 3;}}}
        }
    };
    return 0;
}
fn main()->i32 {
    if check(0.1)!=0 || check(1.7976931348623157e308)!=0 || check(5e-324)!=0 || check(-0.0)!=0 {return 1;}
    float.parse_f64("1e309") match {.err(_)=>{},.ok(_)=>{return 2;}};
    float.parse_f64("1e-9999") match {.err(_)=>{},.ok(_)=>{return 3;}};
    float.parse_f64("1.2x") match {.err(_)=>{},.ok(_)=>{return 4;}};
    float.format_f32(0.1f32) match {.err(_)=>{return 5;},.ok(formatted)=>{float.parse_f32(formatted.bytes[..formatted.len]^) match {.err(_)=>{return 6;},.ok(parsed)=>{if parsed!=0.1f32{return 7;}}}}};
    let path="TEST_FILE_PATH";
    io.create_write(path,384) match {
        .err(_)=>{return 8;},
        .ok(file)=>{
            var writer=buffered_io.writer(file);
            var at:i64=0;
            while at<200 {buffered_io.write_byte(writer~,u8(at%127)) match {.err(_)=>{return 9;},.ok(_)=>{}};at+=1;}
            buffered_io.finish(writer) match {.err(_)=>{return 10;},.ok(file)=>{}}
        }
    };
    io.open_read(path) match {
        .err(_)=>{return 11;},
        .ok(file)=>{
            var reader=buffered_io.reader(file);
            var at:i64=0;
            while at<200 {buffered_io.read_byte(reader~) match {.err(_)=>{return 12;},.ok(byte)=>{byte match {Option.None()=>{return 13;},Option.Some(value)=>{if value!=u8(at%127){return 14;}}}}};at+=1;}
            buffered_io.read_byte(reader~) match {.err(_)=>{return 15;},.ok(byte)=>{byte match {Option.None()=>{},Option.Some(_)=>{return 16;}}}}
        }
    };
    return 0;
}