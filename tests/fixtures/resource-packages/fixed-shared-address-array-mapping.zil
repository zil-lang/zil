struct Batch<@a,@b>{left:[i32^a;2],right:[i32^b;2],}
fn make<@a,@b>(x:i32^a,y:i32^a,z:i32^b,w:i32^b)->Batch<@b, @a>{
    return Batch::<@b, @a>{left:[z,w],right:[x,y]};
}
fn relay<@a,@b>(batch:Batch<@b, @a>)->Batch<@b, @a>{return batch;}
fn left<@a,@b>(batch:Batch<@b, @a>^)->i32^b{return batch.left[0];}
fn right<@a,@b>(batch:Batch<@b, @a>^)->i32^a{return batch.right[1];}
fn main()->i32{
    var x=1;
    var y=2;
    var z=3;
    var w=4;
    let original=make(x^,y^,z^,w^);
    let copied=original;
    let batch=relay(copied);
    let a=left(batch^);
    let b=right(batch^);
    x=8;
    w=9;
    if a.**10+b.*==32{return 0;}
    return 1;
}
