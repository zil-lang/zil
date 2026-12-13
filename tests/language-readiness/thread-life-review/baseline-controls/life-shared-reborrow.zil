fn freeze(p:i32~)->i32^{return p.*^}
fn main()->i32{var x=12;let p=freeze(x~);return p.*-12}
