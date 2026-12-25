enum Poll<T> { Pending(), Ready(T), }
struct Pair{left:i32,right:i32,}
fn ready<@a>(pointer:Pair^a)->Poll<Pair^a>{return Poll::<Pair^a>.Ready(pointer);}
fn main()->i32{
 let pair=Pair{left:17,right:25};
 ready(pair^) match {
  Poll.Pending()=>{return 1;},
  Poll.Ready(pointer)=>{return pointer.left+pointer.right-42;}
 };
}
