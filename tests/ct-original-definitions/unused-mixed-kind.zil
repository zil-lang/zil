struct Stamp<@a,T:Copy,#N:i32> { n:i32, }
fn bad<T:Copy,#N:i32,@a>(marker:Type)->Type {
    return Stamp::<T, @a, N>;
}
fn main()->i32 { return 0; }
