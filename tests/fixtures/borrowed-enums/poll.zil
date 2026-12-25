enum Poll<T> { Pending(), Ready(T), }
fn ready<@a>(pointer:i32^a)->Poll<i32^a>{return Poll::<i32^a>.Ready(pointer);}
fn pending<@a>(pointer:i32^a)->Poll<i32^a>{return Poll::<i32^a>.Pending();}
fn select<@a>(first:i32^a,second:i32^a)->Poll<i32^a>{return ready(first);}
fn relay<@a>(value:Poll<i32^a>)->Poll<i32^a>{return value;}
fn read<@a>(value:Poll<i32^a>)->i32{
 let local=relay(value);
 local match {
  Poll.Pending()=>{return 3;},
  Poll.Ready(pointer)=>{return pointer.*;}
 };
}
fn main()->i32{
 let number=39;
 var other=1;
 let empty=pending(other^);
 other=9;
 let selected=select(number^,other^);
 other=11;
 return read(empty)+read(selected)+other-53;
}
