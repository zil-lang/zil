fn identity<T:Value>(value:T)->T{return value}
fn sum<@a,@b>(first:i32^a,second:i32^b)->i32{
 let pair=identity::<(i32^a,i32^b)>((first,second))
 let (left,right)=pair
 return left.*+right.*
}
fn main()->i32{var first:i32=20;var second:i32=22;return sum(first^,second^)-42}
