fn identity<@a,@b>(items:[i32^b;2]^a)->[i32^b;2]^a{return items;}
fn select<@a,@b>(items:[i32^b;2]^a)->i32^b{return items[1];}
fn main()->i32{
    var first=7;
    var second=9;
    let items=[first^,second^];
    let window=identity(items^);
    let copied=window;
    let pointer=select(copied);
    first=11;
    if pointer.*==9{return 0;}
    return 1;
}
