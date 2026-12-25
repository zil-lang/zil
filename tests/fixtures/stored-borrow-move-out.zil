struct Session<@a>{bytes:Vec<u8>,pointer:i32~a,}
fn make<@a>(pointer:i32~a)->Session<@a>{
 return Session::<@a>{bytes:Vec.new(),pointer:pointer};
}
fn exchange<@a>(session:Session<@a>~,next:i32~a)->i32~a{
 let previous=move_out(session.pointer);
 session.pointer=next;
 return previous;
}
fn main()->i32{
 var old=1;
 var next=41;
 if true{
  var session=make(old~);
  let previous=exchange(session~,next~);
  previous.*=previous.*+1;
  let current=session.pointer;
  current.*=current.*+1;
 }
 if old==2 && next==42{return 0;}
 return 1;
}
