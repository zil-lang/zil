package Session<@a>{manages bytes:ByteBuffer;pointer:i32~a}
fn make<@a>(pointer:i32~a)->Session<@a>{return Session::<@a>{bytes:bytes_new(),pointer:pointer}}
fn exchange<@a>(session:Session<@a>~,next:i32~a)->i32~a{
 session.pointer=next
 return session.pointer
}
fn main()->i32{
 var old=1
 var next=41
 if true{
  var session=make(old~)
  let child=exchange(session~,next~)
  child.*=child.*+1
  old=7
 }
 if old==7 && next==42{return 0}
 return 1
}
