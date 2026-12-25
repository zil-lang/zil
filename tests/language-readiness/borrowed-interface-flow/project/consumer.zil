import api;

pub fn next_copy<I:api.LendingIterator>(cursor:I~)->Option<I.Item>{
    cursor.next() match {
        Option.Some(value)=>{return Option::<I.Item>.Some(value.*);},
        Option.None()=>{return Option::<I.Item>.None();}
    };
}
