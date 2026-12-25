fn make<@a>(first:i32^a,second:i32^a)->[i32^a;2]{return [first,second];}
fn relay<@a>(items:[i32^a;2])->[i32^a;2]{return items;}
fn select<@a>(items:[i32^a;2])->i32^a{return items[1];}
fn main()->i32{
    var first=7;
    var second=9;
    let original=make(first^,second^);
    let copied=original;
    let items=relay(copied);
    let pointer=select(items);
    first=11;
    if pointer.*==9{return 0;}
    return 1;
}
