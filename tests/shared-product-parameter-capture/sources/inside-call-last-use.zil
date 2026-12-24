struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
fn render(panel:Panel^,items:Vec<Panel>)->i32{let body=()->i32=>panel.count;let count=body();items.reserve(2);return count;}
fn main()->i32{let items:Vec<Panel>=Vec.new();items.reserve(1);items.push(Panel{mark:Mark{n:3},count:7});return render(items.at(0),items)-7;}
