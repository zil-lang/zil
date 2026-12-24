extern "C" fn leak(value:Type)->i32;
fn main()->i32 { trust { return leak(#(i32)); } }
