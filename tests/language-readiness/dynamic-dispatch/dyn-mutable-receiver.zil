trait Change{fn set(self:Self~,value:i32)->();fn replace(self:Self~,value:i32)->i32;}
struct A{n:i32,}
struct B{n:i32,}
impl Change for A{
    fn set(self:Self~,value:i32)->(){self.n=value;return ();}
    fn replace(self:Self~,value:i32)->i32{self.n=value;return self.n;}
}
impl Change for B{
    fn set(self:Self~,value:i32)->(){self.n=7;return ();}
    fn replace(self:Self~,value:i32)->i32{self.n=7;return self.n;}
}
fn apply(target:dyn Change~,value:i32)->(){return target.set(value);}
fn replace_it(target:dyn Change~,value:i32)->i32{return target.replace(value);}
fn select(which:bool)->i32{
    var a=A{n:1};
    var b=B{n:2};
    if which {
        apply(a~,20);
        let before=a.n;
        let after=replace_it(a~,30);
        return before+after+a.n+b.n;
    } else {
        apply(b~,22);
        let before=b.n;
        let after=replace_it(b~,50);
        return before+after+a.n+b.n;
    }
}
extern "C" fn getchar()->i32;
fn main()->i32{var value:i32=0;unsafe{value=getchar();}return select(value==49);}
