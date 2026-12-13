fn select<@b,@a>(right:i32~b,left:i32~a)->i32~a{return left.*~}
fn relay<@left,@right>(x:i32~left,y:i32~right)->i32~left{return select(y,x)}
fn main()->i32{var x=2;var y=9;let p=relay(x~,y~);p.*+=3;return x+y-14}
