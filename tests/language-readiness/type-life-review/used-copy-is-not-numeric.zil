fn wrong<@a,T:Copy>(value:T^a)->T{return value.*+value.*;}
fn main()->i32{let value=7;return wrong::<i32>(value^)-14;}
