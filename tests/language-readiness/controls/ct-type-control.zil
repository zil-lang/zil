fn select()->Type{return i32;}
fn main()->i32{let n:#(select())=7;return n-7;}
