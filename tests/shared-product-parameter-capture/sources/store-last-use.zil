struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
fn render(panel:Panel^)->i32{let body=()->i32=>panel.count;return body();}
fn main()->i32{let items:Vec<Panel>=Vec.new();items.reserve(1);items.push(Panel{mark:Mark{n:3},count:7});let count=render(items.at(0));items.reserve(2);items.pop();return count-7;}
