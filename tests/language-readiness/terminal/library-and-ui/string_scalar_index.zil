import std.string;
fn main()->i32 {
    string.from_utf8("A猫🙂",32) match {
        .err(_)=>{return 1;},
        .ok(text)=>{
            string.scalar_at_index(text^,0) match {.err(_)=>{return 2;},.ok(value)=>{if value!=65{return 3;}}};
            string.scalar_at_index(text^,1) match {.err(_)=>{return 4;},.ok(value)=>{if value!=29483{return 5;}}};
            string.scalar_at_index(text^,2) match {.err(_)=>{return 6;},.ok(value)=>{if value!=128578{return 7;}}};
            string.scalar_at_index(text^,3) match {.ok(_)=>{return 8;},.err(_)=>{}};
            string.scalar_at_index(text^,-1) match {.ok(_)=>{return 9;},.err(_)=>{}};
            return 0;
        }
    };
}
