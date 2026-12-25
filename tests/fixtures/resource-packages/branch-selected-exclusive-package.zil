struct Child<@a>{bytes:Vec<u8>,pointer:i32~a,}
struct Outer<@a>{child:Child<@a>,}
fn make<@a>(pointer:i32~a)->Outer<@a>{
    var bytes=Vec.new();
    bytes.reserve(1);
    bytes.push(65u8);
    return Outer::<@a>{child:Child::<@a>{bytes:bytes,pointer:pointer}};
}
fn choose<@a,@b>(flag:bool,left:Outer<@a>~b,right:Outer<@a>~b)->Outer<@a>~b{
    if flag{return left;}
    return right;
}
fn bump<@a,@b>(left:Outer<@a>~b,right:Outer<@a>~b){
    let selected=choose(true,left,right);
    let pointer=selected.child.pointer;
    pointer.*=pointer.*+1;
    let other=left.child.pointer;
    other.*=17;
}
fn main()->i32{return 0;}
