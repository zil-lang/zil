struct Holder<@b>{pointer:i32^b,}
fn hold<@b>(pointer:i32^b)->Holder<@b>{return Holder::<@b>{pointer:pointer};}
fn select<@h,@b>(left:Holder<@b>~h,right:Holder<@b>~h,choose:bool)->Holder<@b>~h{
 if choose{return left;}
 return right;
}
fn make<@h,@b>(left:Holder<@b>~h,right:Holder<@b>~h,replacement:i32^b,choose:bool)->#Fn()->i32{
 let target=select(left,right,choose);
 return move()=>{let selected=target;selected.pointer=replacement;return 0;};
}
fn run(choose:bool)->i32{
 let a=10;
 let b=20;
 let replacement=12;
 var left=hold(a^);
 var right=hold(b^);
 let f=make(left~,right~,replacement^,choose);
 f();
 let x=left.pointer.*;
 let y=right.pointer.*;
 if choose{return x+y-32;}
 return x+y-22;
}
fn main()->i32{return run(true)+run(false);}
