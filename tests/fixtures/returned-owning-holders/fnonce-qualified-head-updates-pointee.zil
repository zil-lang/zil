struct Holder<@b>{pointer:i32^b}
fn hold<@b>(pointer:i32^b)->Holder<@b>{return Holder::<@b>{pointer:pointer}}
fn make<@a,@b>(holder:Holder<@b>~a,other:i32^b)->impl FnOnce()->Holder<@b>~a{
 return move()=>{
  let pointer=give holder
  pointer.pointer=other
  return give pointer
 }
}
fn main()->i32{
 var value=20
 let other=22
 var holder=hold(value^)
 let f=make(holder~,other^)
 let pointer=f()
 if pointer.pointer.*!=22{return 1}
 value=21
 return value+pointer.pointer.*-43
}
