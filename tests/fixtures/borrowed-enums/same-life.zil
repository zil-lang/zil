enum Choice<@a>{Empty,Left(i32^a),Right(i32^a),}
fn select<@a>(left:i32^a,right:i32^a)->Choice<@a>{
 return Choice::<@a>.Left(left);
}
fn relay<@a>(value:Choice<@a>)->Choice<@a>{return value;}
fn main()->i32{
 let left=17;
 var right=2;
 let local=relay(select(left^,right^));
 right=25;
 local match {
  Choice.Empty()=>{return 1;},
  Choice.Left(pointer)=>{return pointer.*+right-42;},
  Choice.Right(pointer)=>{return pointer.*-42;}
 };
}
