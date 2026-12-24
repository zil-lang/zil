struct Buffer { data:Vec<u8>, }
fn view(value:Buffer^)->[u8]^ {return value.data.as_slice();}
fn id(n:i32)->i32{return n;}
fn plus(n:i32)->i32{return n+1;}
fn identity<T>(value:T)->T{return value;}
fn edit<@a,@b>(first:i32~a,second:i32~b,select:bool){
 let pair=identity::<(i32~a,i32~b)>((first,second));
 var (left,right)=pair;
 var f:fn(i32)->i32=id;
 if select{f=plus;}
 left.*=f(left.*+right.*);
}
fn main()->i32{
 let owner=Buffer{data:Vec.new()};
 if view(owner^).len()!=0{return 1;}
 var a:i32=20;
 var b:i32=21;
 edit(a~,b~,true);
 return a-42;
}
