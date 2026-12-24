struct Multi<@a,@b>{bytes:Vec<u8>,left:i32~a,right:i32~b,}
fn make<@a,@b>(left:i32~a,right:i32~b)->Multi<@a, @b>{
    return Multi::<@a, @b>{bytes:Vec.new(),left:left,right:right};
}
fn apply<@a,@b>(value:Multi<@a, @b>~){
    let left=value.left;
    let right=value.right;
    left.*=left.*+2;
    right.*=right.*+3;
    value.bytes.push(65u8);
}
fn main()->i32{
    var a=18;
    var b=19;
    if true {
        var value=make(a~,b~);
        apply(value~);
    }
    if a==20 && b==22 {return 0;}
    return 1;
}
