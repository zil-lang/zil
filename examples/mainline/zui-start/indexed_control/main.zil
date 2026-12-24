extern "C" fn putchar(code:i32)->i32;
struct Mark{code:i32,}
impl Drop for Mark{fn drop(self~) {unsafe{putchar(self.code);}}}
struct Node<F>{mark:Mark,callback:F,id:i32,parent:i32,}
fn counter(start:i32)->#Fn~()->i32{var n=start;return move()=>{n+=1;return n;};}
fn node<F:Fn~()->i32>(f:F,id:i32,parent:i32)->Node<F>{return Node::<F>{mark:Mark{code:64+id},callback:f,id:id,parent:parent};}
fn seed<T>(value:T)->Vec<T>{let items:Vec<T>=Vec.new();items.reserve(8);items.push(value);return items;}
fn release<T>(item:T){}
fn erase<T>(items:Vec<T>,at:i64)->i32!(){
 let count=items.len();
 if at<0||at>=count{return 9;}
 let suffix:Vec<T>=Vec.new();
 if !suffix.reserve(count){return 1;}
 while items.len()>at+1{let moved=items.pop()!;suffix.push(moved);}
 release(items.pop()!);
 while suffix.len()>0{let moved=suffix.pop()!;items.push(moved);}
 return 0;
}
fn main()->i32!(){
 let items=seed(node(counter(10),1,0));
 items.push(node(counter(20),2,1));
 items.push(node(counter(30),3,1));
 if items.at_mut(0).callback()!=11{return 2;}
 if items.at_mut(1).callback()!=21{return 3;}
 if items.at_mut(2).callback()!=31{return 4;}
 let removed=erase(items,1)!;
 if removed!=0{return 5;}
 if items.len()!=2{return 6;}
 if items.at(0).id!=1||items.at(1).id!=3{return 7;}
 if items.at(1).parent!=1{return 8;}
 if items.at_mut(0).callback()!=12{return 10;}
 if items.at_mut(1).callback()!=32{return 11;}
 unsafe{putchar(33);}
 return 0;
}
