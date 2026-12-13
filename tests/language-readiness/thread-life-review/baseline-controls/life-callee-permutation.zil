fn select(right:i32~,left:i32~)->i32~{return left.*~}
fn relay(x:i32~,y:i32~)->i32~{return select(y,x)}
fn main()->i32{var x=2;var y=9;let p=relay(x~,y~);p.*+=3;return x+y-14}
