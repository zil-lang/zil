fn identity<T:Value>(value:T)->T{return value}
fn sum<@a,@b,@c>(first:i32^a,second:i32^b,third:i32^c)->i32{
 let triple=identity::<((i32^a,i32^b),i32^c)>(((first,second),third))
 let (pair,last)=triple
 let (left,right)=pair
 return left.*+right.*+last.*
}
fn main()->i32{var first:i32=10;var second:i32=20;var third:i32=12;return sum(first^,second^,third^)-42}
