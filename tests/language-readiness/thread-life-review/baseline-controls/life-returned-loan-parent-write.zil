fn relay(p:i32~)->i32~{return p.*~}
fn main()->i32{var x=5;let p=x~;let q=relay(p.*~);p.*=9;return q.*}
