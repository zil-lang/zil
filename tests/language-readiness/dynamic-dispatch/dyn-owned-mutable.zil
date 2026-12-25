trait Change{fn set(self:Self~,value:i32)->();fn read(self:Self^)->i32;}
struct A{data:Vec<u8>,pub n:i32,}
struct B{data:Vec<u8>,pub n:i32,pub extra:i32,}
impl Change for A{
    fn set(self:Self~,value:i32)->(){self.n=value;return ();}
    fn read(self:Self^)->i32{return self.n;}
}
impl Change for B{
    fn set(self:Self~,value:i32)->(){self.extra=value;return ();}
    fn read(self:Self^)->i32{return self.extra;}
}
fn select(which:bool)->Box<dyn Change>!DynCreateError{
    if which{return box_new::<dyn Change>(A{data:Vec.new(),n:1});}
    return box_new::<dyn Change>(B{data:Vec.new(),n:2,extra:3});
}
fn run(which:bool,value:i32)->i32!DynCreateError{
    var owned=select(which)!;
    owned.set(value);
    return owned.read();
}
fn main()->i32{
    let left=run(true,7);
    let right=run(false,9);
    var total:i32=0;
    left match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    right match {.ok(v)=>{total+=v;},.err(_)=>{return 100;}};
    return total;
}
