import iter;

pub struct ArrayCursor<T:Copy>{values:[T;2],index:usize,}

pub fn make<T:Copy>(first:T,second:T)->ArrayCursor<T>{
    return ArrayCursor::<T>{values:[first,second],index:0usize};
}

impl<T:Copy> iter.LendingIterator for ArrayCursor<T>{
    type Item:Copy=T;
    fn next<@p>(self:Self~p)->Option<T^p>{
        if self.index>=2usize{return Option::<T^p>.None();}
        let i=self.index;
        self.index+=1usize;
        return Option::<T^p>.Some(self.values[i]^);
    }
}
