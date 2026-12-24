trait Change{
    fn update(self:Self~)->();
    fn wrapped(self:Self~)->(){return self.update();}
}
struct A{n:i32,}
struct B{n:i32,}
impl Change for A{fn update(self:Self~)->(){self.n=20;return ();}}
impl Change for B{fn update(self:Self~)->(){self.n=7;return ();}}
fn run(x:dyn Change~)->(){return x.wrapped();}
extern "C" fn getchar()->i32;
fn main()->i32{
    var a=A{n:1};var b=B{n:2};var input:i32=0;
    unsafe{input=getchar();}
    if input==49 {run(a~);} else {run(b~);}
    return a.n+b.n;
}
