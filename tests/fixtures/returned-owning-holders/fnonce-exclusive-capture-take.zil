fn make<@a>(value:i32~a)->impl FnOnce()->i32~a{
 return move()=>give value
}
fn main()->i32{
 var value=20
 let f=make(value~)
 let pointer=f()
 pointer.*+=2
 return pointer.*-22
}
