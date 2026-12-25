struct View<@a>{value:i32^a,}
fn identity<T>(value:T)->T{return value;}
fn sum<@a,@b>(first:i32^a,second:i32^b)->i32 {
 let output=identity::<(View<@a>,View<@b>)>((View::<@a>{value:first},View::<@b>{value:second}));
 let (left,right)=output;
 return left.value.*+right.value.*;
}
fn main()->i32{var left:i32=20;var right:i32=22;return sum(left^,right^)-42;}
