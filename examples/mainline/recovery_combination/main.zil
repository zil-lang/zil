import model;
import api;
extern "C" fn putchar(n:i32)->i32;
struct Token{code:i32,}
impl Drop for Token{fn drop(self~) {unsafe{putchar(self.code);}}}
struct Buffers{b:Vec<u8>,c:Vec<u8>,}
fn value()->i64{
 let token=Token{code:84};
 var p=Buffers{b:Vec.new(),c:Vec.new()};
 if !p.b.reserve(4){return -1;}
 if !p.b.push(2u8){return -1;}
 let view=p.b.as_slice();
 let old=p.c;
 p.c=Vec.new();
 if !p.c.reserve(16){return -2;}
 if !p.c.push(40u8){return -3;}
 let seed=#(model.pack(40));
 let callback=(n:api.Number,s:api.Switch)=>{
  s match {
   model.Flag.N(on)=>{if on{return model.pack(model.unpack(n)+2);}return n;},
   model.Flag.Off()=>{return n;}
  }
 };
 let answer=api.apply(callback^,seed,model.on());
 return model.unpack(answer)+i64(view[0])+old.len()-2;
}
