struct String{data:Vec<u8>,}
struct TextEntry{key:String,value:i64,}
struct StringMap{entries:Vec<TextEntry>,}
fn length(map:StringMap^)->i64{return map.entries.len();}
fn fail(map:StringMap~,key:String)->i32!TextEntry{return .err(TextEntry{key:key,value:7});}
fn main()->i32{let key=String{data:Vec.new()};var map=StringMap{entries:Vec.new()};fail(map~,key) match {.ok(_)=>{return 0;},.err(_)=>{return 1;}};}
