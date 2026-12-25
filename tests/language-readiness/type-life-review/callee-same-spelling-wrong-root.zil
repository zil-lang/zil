fn keep<T:Copy,@a,@b>(first:T^a,second:T^b)->T^a{return first;}
fn wrong<U:Copy,@a,@b>(first:U^a,second:U^b)->U^a{return keep(second,first);}
fn main()->i32{return 0;}
