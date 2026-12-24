struct Nominal{x:i32,}fn bad<T>(x:T)->i32 where T:Copy=>x.x;fn main()->i32=>0;
