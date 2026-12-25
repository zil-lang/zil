
extern "C" fn putchar(n:i32)->i32;
struct R{code:i32,}
impl Drop for R{fn drop(self~) {unsafe{putchar(self.code);}}}
struct Point{x:i32,y:i32,}
struct Cell{owner:R,samples:[i32;3],point:Point,tag:i32,}
fn cell(n:i32)->Cell=>Cell{owner:R{code:n},samples:[1,2,3],point:Point{x:4,y:5},tag:n};
fn empty()->Vec<Cell>{return Vec.new();}
fn read(v:Cell^)->i32=>v.tag;
fn bump(v:Cell~, delta:i32)->i32{v.tag+=delta;return v.tag;}
fn main()->i32{let s=empty();s.reserve(8);s.push(cell(65));s.push(cell(66));let v=s.at_mut(0);v.owner.code=90;return 0;}