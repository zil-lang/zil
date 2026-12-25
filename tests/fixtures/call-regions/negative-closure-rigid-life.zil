fn bad<@a,@b>(left:i32^a,right:i32^b) {
    let consume=(argument:i32^a)=>{};
    consume(right);
}
fn main()->i32{return 0;}
