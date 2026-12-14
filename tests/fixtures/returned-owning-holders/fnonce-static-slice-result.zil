struct Token{value:i32}
fn consume(token:Token){}
fn make(token:Token)->impl FnOnce()->[u8]^{
 let text="abc"
 return move()=>{consume(token);return text}
}
fn main()->i32{
 let f=make(Token{value:1})
 let text=f()
 return i32(text[0])+i32(text.len())-100
}
