struct Stamp<@a,T:Copy,#N:i32> { n:i32, }
fn unused<T:Copy,#N:i32,@a>(marker:Type)->Type {
    return Stamp::<@a, T, N>;
}
fn main()->i32 { return 43; }
