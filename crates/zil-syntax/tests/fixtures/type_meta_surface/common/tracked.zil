import impl_generators as derive;
pub struct Tracked { pub code:i32, }
#emit derive.drop_impl(Tracked);
