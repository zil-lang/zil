fn make<@a>(bytes:[u8]~a)->impl FnOnce()->[u8]~a{return move()=>give bytes}
fn main()->i32{
 var bytes=[7u8,20u8,21u8,9u8]
 let f=make(bytes[1..3]~)
 let view=f()
 view[1]+=1u8
 let result=i32(view[0])+i32(view[1])+i32(view.len())
 bytes[0]=21u8
 return result+i32(bytes[0])-65
}
