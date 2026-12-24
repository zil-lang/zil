import combine;
import io;
struct End{code:i32,}
impl Drop for End{fn drop(self~) {io.emit(self.code);}}

fn main()->i32!bool{
    let end=End{code:84};
    let f=move (n:i64)->i64!bool=>{
        let observed=end.code;
        io.emit(80);
        return n+1;
    };
    let result=combine.run(f^,0)!;
    if result!=49{return .err(true);}
    io.emit(83);
    return 0;
}
