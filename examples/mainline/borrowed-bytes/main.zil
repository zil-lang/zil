import model;
import operations;
import visits;
extern "C" fn getchar()->i32;

fn main()->i32!bool{
    var input=0;
    unsafe{input=getchar();};
    let count=input-48;
    if count<0||count>3{return 9;};
    let outer=model.mark(90);
    let source=operations.make();
    if !source.reserve(1){return .err(true);};
    if !source.push(u8(65)){return .err(true);};
    let source_guard=model.mark(83);
    let target=operations.make();
    let target_guard=model.mark(84);
    let read=source;
    let edit=target;
    let view=source.as_slice();
    let callback=()->i32!bool=>{
        let attempt=model.mark(70);
        return operations.read(read)+operations.append(edit)!;
    };
    var total=0;
    for i in 0..count{total+=visits.step(callback^)!;};
    let anchor=i32(view[0]);
    if !operations.clear(source)||!operations.clear(target){return .err(true);};
    operations.consume(target);
    return total-(count+count*(count+1)/2)+anchor-65;
}
