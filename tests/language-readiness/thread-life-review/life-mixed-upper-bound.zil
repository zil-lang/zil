fn choose<@a>(ignored:i32^a,value:i32~a)->i32~a{return value}
fn main()->i32{let x=3;var y=8;let p=choose(x^,y~);p.*+=2;return x+y-13}
