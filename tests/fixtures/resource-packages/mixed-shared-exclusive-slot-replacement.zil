struct Session<@a,@b>{bytes:Vec<u8>,left:i32^a,right:i32~b,}
fn make<@a,@b>(left:i32^a,right:i32~b)->Session<@a, @b>{
    return Session::<@a, @b>{bytes:Vec.new(),left:left,right:right};
}
fn replace<@a,@b>(session:Session<@a, @b>~,next:i32~b){
    session.right=next;
}
fn main()->i32{
    var left=1;
    var old=2;
    var next=3;
    if true {
        var session=make(left^,old~);
        let detached=session.left;
        replace(session~,next~);
        old=7;
        if detached.*!=1{return 1;}
        let current=session.right;
        current.*=current.*+1;
    }
    if old==7 && next==4{return 0;}
    return 2;
}
