import protocol;

pub fn next_tagged<@a,I:protocol.LendingIterator+protocol.Tag,T:Copy>(cursor:I~a,tag:T)->Option<I.Item^a> {
    let actual=cursor.tag();
    if actual<0 {return Option::<I.Item^a>.None();}
    let copied=tag;
    let copied_again=tag;
    return cursor.next();
}

// A failed growth returns the exact incoming owner; existing elements stay put.
pub fn collect<T>(items:Vec<T>,item:T)->()!T {
    let length=items.len();
    if length>=4611686018427387903 || !items.reserve(length+1) {return .err(item);}
    return items.push(item);
}
