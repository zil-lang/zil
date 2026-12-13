struct Holder<@b>{pointer:i32^b}
fn hold<@b>(pointer:i32^b)->Holder<@b>{return Holder::<@b>{pointer:pointer}}
fn select<@h,@b>(left:Holder<@b>~h,right:Holder<@b>~h,choose:bool)->Holder<@b>~h{
 if choose{return give left}
 return give right
}
fn make<@h,@b>(left:Holder<@b>~h,right:Holder<@b>~h,replacement:i32^b,choose:bool)->impl FnOnce()->i32{
 let target=select(give left,give right,choose)
 return move()=>{let selected=give target;selected.pointer=replacement;return 0}
}
fn run(choose:bool)->i32{
 let a=10
 let b=20
 let replacement=12
 var left=hold(a^)
 var right=hold(b^)
 let f=make(left~,right~,replacement^,choose)
 f()
 let x=left.pointer.*
 let y=right.pointer.*
 if choose{return x+y-32}
 return x+y-22
}
fn main()->i32{return run(true)+run(false)}
