import std.string;
pub struct TextEntry { pub key:string.String, pub value:i64, }
pub struct StringMap { entries:Vec<TextEntry>, }
fn fail(map:StringMap~,key:string.String)->i32!TextEntry {
    return .err(TextEntry{key:key,value:7});
}
fn main()->i32 {
    let key=string.empty();
    var map:StringMap=StringMap{entries:Vec.new()};
    fail(map~,key) match {
        .ok(_)=>{return 0;},
        .err(_)=>{return 1;}
    };
}
