fn choose<@a>(shared:i32^a,unique:i32~a)->i32~a{return unique}
fn main()->i32{var x=5;let p=choose(x^,x~);return p.*}
