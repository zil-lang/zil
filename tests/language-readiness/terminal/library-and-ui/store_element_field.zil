struct Cell {pub key:i64,pub value:i64,}
struct Map {prefix:i64,slots:Vec<Cell>,suffix:i64,}
fn bump(value:Map~,index:i64)->i64 {
    let item=value.slots.at_mut(index);
    item.value+=1;
    return item.value;
}
fn main()->i32 {
    var value=Map{prefix:7,slots:Vec.new(),suffix:5};
    if !value.slots.reserve(2) {return 1;}
    value.slots.push(Cell{key:1,value:40});
    value.slots.push(Cell{key:2,value:80});
    if bump(value~,0)!=41 || bump(value~,1)!=81 {return 2;}
    if value.prefix!=7 || value.suffix!=5 {return 3;}
    if value.slots.at(0).value!=41 || value.slots.at(1).value!=81 {return 4;}
    return 0;
}
