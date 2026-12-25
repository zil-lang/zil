import std.store;
fn dispatch<F:Fn~(i64)->i32>(callback:F~,value:i64)->i32 {return callback(value);}
fn main()->i32 {
    let items:Vec<i64>=store.new();
    if !store.reserve(items,1) {return 1;}
    store.push(items,10) match {.err(_)=>{return 2;},.ok(_)=>{}};
    var calls:i32=0;
    var append=move(value:i64)->i32=>{
        calls+=1;
        if calls!=1 || value!=20 {return 3;}
        let length=store.len(items);
        let capacity=store.capacity(items);
        if length!=1 || capacity!=1 || items.at(0).*!=10 {return 4;}
        store.push_growing(items,value) match {
            .err(returned)=>{
                if returned!=20 || store.len(items)!=length || store.capacity(items)!=capacity {return 5;}
                if items.at(0).*!=10 {return 6;}
                store.push_growing(items,returned) match {
                    .err(_)=>{return 7;},
                    .ok(_)=>{}
                }
            },
            .ok(_)=>{}
        };
        if store.len(items)!=2 || store.capacity(items)!=2 {return 8;}
        if items.at(0).*!=10 || items.at(1).*!=20 || calls!=1 {return 9;}
        return 0;
    };
    return dispatch(append~,20);
}
