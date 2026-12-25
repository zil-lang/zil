struct Bundle<@a,T:Copy,#N:i32>{flag:bool,small:u8,wide:u16,int:i32,signed:i64,count:u64,index:usize,narrow:f32,large:f64,unit:(),}
fn make<T:Copy,#N:i32,@a>(marker:Type)->Bundle<@a, T, N>{return Bundle::<@a, T, N>{flag:true,small:9u8,wide:300u16,int:N,signed:i64(42),count:43u64,index:44usize,narrow:4.5f32,large:1.5f64,unit:()};}
fn forward<@a,#N:i32,T:Copy>(marker:Type)->Bundle<@a, T, N>{return make::<T, N, @a>(marker);}
fn result<@s>(p:i32^s)->i32{let value:Bundle<@s, bool, 42>=#(forward::<@s, 42, bool>(bool));if !value.flag{return 1;}if value.small!=9u8{return 2;}if value.wide!=300u16{return 3;}if value.int!=42{return 4;}if value.signed!=i64(42){return 5;}if value.count!=43u64{return 6;}if value.index!=44usize{return 7;}if value.narrow!=4.5f32{return 8;}if value.large!=1.5f64{return 9;}return value.int;}
fn main()->i32{let n=0;return result(n^);}
