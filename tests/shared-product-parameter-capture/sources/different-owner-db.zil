struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
struct DB{left:Vec<Panel>,right:Vec<Panel>,}
fn render(panel:Panel^,db:DB)->i32{let body=()->i32=>panel.count;return body();}
fn main()->i32{let left:Vec<Panel>=Vec.new();left.reserve(1);left.push(Panel{mark:Mark{n:3},count:7});let right:Vec<Panel>=Vec.new();let db=DB{left:left,right:right};let other_left:Vec<Panel>=Vec.new();let other_right:Vec<Panel>=Vec.new();let other=DB{left:other_left,right:other_right};return render(db.left.at(0),other)-7;}