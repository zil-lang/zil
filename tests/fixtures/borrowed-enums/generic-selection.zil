enum Selection<T,U>{Left(T),Right(U),Empty,}
fn choose<@a,@b>(left:i32^a,right:i32^b,tag:i32)->Selection<i32^a,i32^b>{
 if tag==1{return Selection::<i32^a,i32^b>.Left(left);}
 if tag==2{return Selection::<i32^a,i32^b>.Right(right);}
 return Selection::<i32^a,i32^b>.Empty();
}
fn relay<@a,@b>(value:Selection<i32^a,i32^b>)->Selection<i32^a,i32^b>{return value;}
fn read<@a,@b>(value:Selection<i32^a,i32^b>)->i32{
 let local=relay(value);
 local match {
  Selection.Empty()=>{return 3;},
  Selection.Left(pointer)=>{return pointer.*;},
  Selection.Right(pointer)=>{return pointer.*;}
 };
}
fn main()->i32{
 let left=17;
 let right=22;
 return read(choose(left^,right^,0))+read(choose(left^,right^,1))+read(choose(left^,right^,2))-42;
}
