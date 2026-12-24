struct Token { n:i64, }
struct Holder { marker:Token, }
fn replace(holder:Holder~) { holder.marker=Token{n:22}; }
fn invoke<F:Fn~()->()>(action:F~) { action(); }
fn forward<F:Fn~()->()>(action:F~) { invoke(action); }
fn main()->i32 {
    var holder=Holder{marker:Token{n:11}};
    let old=holder.marker;
    if old.n!=11 {return 2;}
    let target=holder~;
    var action=()=>{ replace(target) };
    forward(action~);
    let current=holder.marker;
    return i32(current.n)-22;
}
