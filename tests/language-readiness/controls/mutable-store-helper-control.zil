struct Mark{n:i32,}
impl Drop for Mark{fn drop(self~){}}
struct Panel{mark:Mark,count:i32,}
fn bump(panel:Panel~){panel.count+=1;}
fn main()->i32{var items:Vec<Panel>=Vec.new();let _ = items.reserve(1);items.push(Panel{mark:Mark{n:3},count:0});bump(items.at_mut(0));let current=items.at(0);return current.count-1;}
