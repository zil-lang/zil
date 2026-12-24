struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
struct DB{left:Vec<Panel>,right:Vec<Panel>,}
fn render(panel:Panel^,items:Vec<Panel>)->i32{let body=()->i32=>panel.count;return body();}
fn main()->i32{let left:Vec<Panel>=Vec.new();left.reserve(1);left.push(Panel{mark:Mark{n:3},count:7});let right:Vec<Panel>=Vec.new();right.reserve(1);right.push(Panel{mark:Mark{n:5},count:7});var db=DB{left:left,right:right};let p=db.left.at(0);let moved:Vec<Panel>=db.left;db.left=db.right;db.right=moved;return render(p,db.right)-7;}
