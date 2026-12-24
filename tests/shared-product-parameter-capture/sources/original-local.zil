struct Mark{n:i32,}
struct Panel{mark:Mark,count:i32,}
fn render(panel:Panel^)->i32{let body=()->i32=>panel.count;return body();}
fn main()->i32{let mark=Mark{n:3};let panel=Panel{mark:mark,count:0};return render(panel^);}
