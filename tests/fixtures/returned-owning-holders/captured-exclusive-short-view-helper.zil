fn make(value:i32~)->#Fn~()->i32^{
 var calls=0;
 return move()=>{calls+=1;return value.*^;};
}
fn view<F:Fn~()->i32^>(f:F~)->i32^{return f();}
fn relay<F:Fn~()->i32^>(f:F~)->i32^{return view(f);}
fn main()->i32{
 var value=21;
 var f=make(value~);
 let first=relay(f~).*;
 let pointer=relay(f~);
 let second=pointer.*;
 let third=relay(f~).*;
 return first+second+third-63;
}
