enum Mix<T,@b>{FromT(T),Other(i32^b),}
fn other<@a,@b>(first:i32^a,second:i32^b)->Mix<i32^a, @b>{
 return Mix::<i32^a, @b>.Other(second);
}
fn get<@a,@b>(value:Mix<i32^a, @b>,fallback:i32^a)->i32^a{
 value match {
  Mix.FromT(pointer)=>{return pointer;},
  Mix.Other(pointer)=>{return fallback;}
 };
}
fn main()->i32{
 let first=17;
 let second=25;
 return get(other(first^,second^),first^).*-17;
}
