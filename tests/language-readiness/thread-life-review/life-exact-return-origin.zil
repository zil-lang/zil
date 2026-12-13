fn first<@a>(left:i32~a,right:i32~a)->i32~a{return left}
fn main()->i32{var x=5;var y=7;let p=first(x~,y~);y=11;p.*=9;return x+y-20}
