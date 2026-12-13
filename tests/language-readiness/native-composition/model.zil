import rules

pub struct MutableHolder<@a> { pointer:i32~a }
pub fn hold<@a>(pointer:i32~a)->MutableHolder<@a> {
    return MutableHolder::<@a>{pointer:pointer};
}
pub fn increment<@a>(holder:MutableHolder<@a>~) {
    let pointer=holder.pointer;
    pointer.*=pointer.*+1;
}
pub fn bump(value:i32)->i32 {
    var result=value;
    if true {
        var holder=hold(result~);
        increment(holder~);
    }
    return result;
}

pub struct Number {pub value:i32}
impl rules.Read for Number {
    type Item:Copy=i32;
    fn read()->Self.Item {return .value;}
}
pub fn number(value:i32)->Number {return Number{value:value};}
