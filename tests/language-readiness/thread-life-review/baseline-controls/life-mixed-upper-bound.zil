fn choose(ignored:i32^,value:i32~)->i32~{return value}
fn main()->i32{let x=3;var y=8;let p=choose(x^,y~);p.*+=2;return x+y-13}
