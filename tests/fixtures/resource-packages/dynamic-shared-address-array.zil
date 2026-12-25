fn choose<@a>(items:[i32^a;2]^,index:i32)->i32^a{return items[index];}
fn main()->i32{
    var first=7;
    var second=9;
    let items=[first^,second^];
    let pointer=choose(items^,1);
    return pointer.*-9;
}
