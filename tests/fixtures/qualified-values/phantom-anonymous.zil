struct Tag<@a>{code:i32,}
fn identity<T>(value:T)->T{return value;}
fn read<@a,@b>(first:i32^a,second:i32^b)->i32{
 let tag=Tag::<@a>{code:first.*};
 let pair=identity::<(Tag<@a>,i32^b)>((tag,second));
 let (retained,view)=pair;
 return retained.code+view.*;
}
fn main()->i32{var first:i32=20;var second:i32=22;return read(first^,second^)-42;}
