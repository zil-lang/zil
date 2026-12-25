enum Choice<@a,@b>{Empty,Left(i32^a),Right(i32^b),}
fn choose<@a,@b>(left:i32^a,right:i32^b,tag:i32)->Choice<@a, @b>{
 if tag==1{return Choice::<@a, @b>.Left(left);}
 if tag==2{return Choice::<@a, @b>.Right(right);}
 return Choice::<@a, @b>.Empty();
}
fn relay<@a,@b>(value:Choice<@a, @b>)->Choice<@a, @b>{return value;}
fn read<@a,@b>(value:Choice<@a, @b>)->i32{
 let local=relay(value);
 local match {
  Choice.Empty()=>{return 3;},
  Choice.Left(pointer)=>{return pointer.*;},
  Choice.Right(pointer)=>{return pointer.*;}
 };
}
fn main()->i32{
 let left=17;
 let right=22;
 return read(choose(left^,right^,0))+read(choose(left^,right^,1))+read(choose(left^,right^,2))-42;
}
