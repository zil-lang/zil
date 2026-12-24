pub trait Change {
    fn apply(self:Self~)->();
    fn wrapped(self:Self~)->(){return self.apply();}
    fn replace(self:Self~,value:i32)->i32;
}
pub struct Meter { pub n:i32, }
impl Change for Meter {
    fn apply(self:Self~)->(){self.n=20;return ();}
    fn replace(self:Self~,value:i32)->i32{self.n=value;return self.n;}
}
pub fn run(x:dyn Change~)->(){return x.wrapped();}
pub fn replace_it(x:dyn Change~,value:i32)->i32{return x.replace(value);}
