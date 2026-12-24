extern "C" fn putchar(value:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct Mixed<@a>{owned:R,pointer:i32^a,}
fn wrap<@a>(pointer:i32^a)->Mixed<@a>{return Mixed::<@a>{owned:R{code:65},pointer:pointer};}
fn make<@a>(holder:Mixed<@a>)->#Fn^()->i32{return move()=>holder.owned.code+holder.pointer.*;}
fn run(fail:bool)->i32!(){let n=1;let f=make(wrap(n^));if fail{return .err(());};return f()-66;}
fn main()->i32{run(true) match {.err(_)=>{},.ok(_)=>{return 1;}};run(false) match {.err(_)=>{return 2;},.ok(value)=>{return value;}};}
