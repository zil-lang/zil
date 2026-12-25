struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
struct DB{left:Vec<Panel>,right:Vec<Panel>,}
fn render(panel:Panel^,items:Vec<Panel>)->i32{let body=()->i32=>panel.count;return body();}
fn main()->i32{let left:Vec<Panel>=Vec.new();left.reserve(1);left.push(Panel{mark:Mark{n:3},count:7});let right:Vec<Panel>=Vec.new();let third:Vec<Panel>=Vec.new();let fourth:Vec<Panel>=Vec.new();let p=left.at(0);var db=DB{left:third,right:right};db.left=fourth;return render(p,db.left)-7;}
