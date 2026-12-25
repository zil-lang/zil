pub struct MutableHolder<@a> { pointer: i64~a, }

pub fn make<@a>(pointer: i64~a) -> MutableHolder<@a> {
    return MutableHolder::<@a> { pointer: pointer };
}

pub fn increment<@a>(holder: MutableHolder<@a>~) {
    let pointer = holder.pointer;
    pointer.* = pointer.* + 1;
}
