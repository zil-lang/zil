fn make(value:u8)->#Fn^()->[u8]^{let buffer=Vec.new();buffer.reserve(1);buffer.push(value);return move()=>buffer.as_slice();}
fn keep<F:Fn^()->[u8]^>(input:F)->F{return input;}
fn relay<F:Fn^()->[u8]^>(input:F)->F{return keep(input);}
fn main()->i32{let first=relay(make(20u8));let second=relay(make(22u8));let left=first();let right=second();return i32(left[0])+i32(right[0])-42;}
