struct Batch<@a>{items:[i32^a;2],}
fn make<@a>(first:i32^a,second:i32^a)->Batch<@a>{
    return Batch::<@a>{items:[first,second]};
}
fn relay<@a>(batch:Batch<@a>)->Batch<@a>{return batch;}
fn select<@a>(batch:Batch<@a>^)->i32^a{return batch.items[1];}
fn main()->i32{
    var first=7;
    var second=9;
    let original=make(first^,second^);
    let copied=original;
    let batch=relay(copied);
    let pointer=select(batch^);
    first=11;
    if pointer.*==9{return 0;}
    return 1;
}
