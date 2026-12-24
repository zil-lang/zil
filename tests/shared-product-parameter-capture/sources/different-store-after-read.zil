struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
fn render(panel:Panel^,other:Vec<Panel>)->i32{let body=()->i32=>panel.count;let count=body();other.reserve(2);return count;}
fn main()->i32{let items:Vec<Panel>=Vec.new();items.reserve(1);items.push(Panel{mark:Mark{n:3},count:7});let other:Vec<Panel>=Vec.new();return render(items.at(0),other)-7;}
