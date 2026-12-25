fn value<@a>(p:i64~a)->i64~a{return p;}fn main()->i32{var n:i64=40;let q=value(n~);q.*+=2;return i32(n);}
