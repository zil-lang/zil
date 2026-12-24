fn identity<T>(value:T)->T{return value;}
fn read<@a>(input:i32^a)->i32{
 let buffer=Vec.new();
 if !buffer.reserve(1){return 1;}
 if !buffer.push(65){return 2;}
 let pair=identity::<(Vec<u8>,i32^a)>((buffer,input));
 let (bytes,view)=pair;
 if !bytes.reserve(64){
  if bytes.len()!=1{return 3;}
  let old=bytes.as_slice();
  if old[0]!=65{return 4;}
  if !bytes.reserve(64){return 5;}
 }
 if bytes.len()!=1{return 6;}
 let data=bytes.as_slice();
 return view.*+i32(data[0])-65;
}
fn main()->i32{var input:i32=42;return read(input^)-42;}
