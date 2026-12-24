import std.iter;
extern "C" fn putchar(value:i32)->i32;
struct Mark {code:i32,}
impl Drop for Mark {fn drop(self~){unsafe{putchar(self.code);}}}
struct Item {mark:Mark, value:i32,}
struct Output {item:Item, value:i32,}
fn run()->i32!() {
    var values:Vec<Item>=Vec.new();
    if !values.reserve(3){return 1;}
    values.push(Item{mark:Mark{code:65},value:1});
    values.push(Item{mark:Mark{code:66},value:2});
    values.push(Item{mark:Mark{code:67},value:3});
    let input=iter.into_iter::<Item>(values);
    let even_mark=Mark{code:80};
    let wrap_mark=Mark{code:87};
    let selected=iter.filter(input,move(value:Item^)=>{let _=even_mark.code; return value.value%2==0;});
    let mapped=iter.map(selected,move(value:Item)=>{let _=wrap_mark.code; let doubled=value.value*2; return Output{item:value,value:doubled};});
    let collected=iter.collect(mapped)!;
    let output=iter.into_vec(collected);
    if output.len()!=1{return 2;}
    let value=output.at(0);
    if value.value!=4 || value.item.value!=2{return 3;}
    return 0;
}
fn main()->i32 {
    run() match {.ok(code)=>{return code;},.err(exhausted)=>{return 4;}};
}
