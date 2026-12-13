fn freeze<@a>(p:i32~a)->i32^a{return p.*^}
fn main()->i32{var x=12;let p=freeze(x~);return p.*-12}
