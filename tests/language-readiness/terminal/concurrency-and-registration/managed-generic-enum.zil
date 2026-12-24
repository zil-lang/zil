extern "C" fn putchar(code:i32)->i32;
struct Token{code:i32,}
impl Drop for Token{fn drop(self~) {unsafe{putchar(self.code);}}}
enum Envelope<T>{Value(T),Empty,}
fn main()->i32{
    let token=Token{code:65};
    let value:Envelope<Token>=Envelope.Value(token);
    value match {
        Envelope.Value(owner)=>{return 0;},
        Envelope.Empty()=>{return 1;}
    };
}
