pub enum Choice<@a,@b>{Empty,Left(i32^a),Right(i32^b),}
pub fn select<@a,@b>(left:i32^a,right:i32^b)->Choice<@a, @b>{
 return Choice::<@a, @b>.Left(left);
}
pub fn relay<@a,@b>(value:Choice<@a, @b>)->Choice<@a, @b>{return value;}
pub fn read<@a,@b>(value:Choice<@a, @b>)->i32{
 let local=relay(value);
 local match {
  Choice.Empty()=>{return 3;},
  Choice.Left(pointer)=>{return pointer.*;},
  Choice.Right(pointer)=>{return pointer.*;}
 };
}
