fn first(left:i32~,right:i32~)->i32~{return left}
fn main()->i32{var x=5;var y=7;let p=first(x~,y~);y=11;p.*=9;return x+y-20}
