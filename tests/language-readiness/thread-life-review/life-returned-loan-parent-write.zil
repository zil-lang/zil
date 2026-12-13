fn relay<@a>(p:i32~a)->i32~a{return p.*~}
fn main()->i32{var x=5;let p=x~;let q=relay(p.*~);p.*=9;return q.*}
