struct Cell {value:i64,}
struct Map {prefix:i64,slots:Vec<Cell>,suffix:i64,}
fn conflict(value:Map~)->i64 {
    let held=value.slots.at(0);
    let edit=value.slots.at_mut(1);
    edit.value+=1;
    return held.value+edit.value;
}
fn main()->i32 {var value=Map{prefix:1,slots:Vec.new(),suffix:2};let _ = value.slots.reserve(2);value.slots.push(Cell{value:1});value.slots.push(Cell{value:2});return i32(conflict(value~));}
