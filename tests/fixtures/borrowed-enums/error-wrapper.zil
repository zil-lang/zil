enum Problem{Missing,}
enum Choice<@a>{Empty,Value(i32^a),}
fn make<@a>(pointer:i32^a,tag:i32)->Choice<@a>!Problem{
 if tag<0{return .err(Problem.Missing());}
 if tag==0{return Choice::<@a>.Empty();}
 return Choice::<@a>.Value(pointer);
}
fn relay<@a>(value:Choice<@a>!Problem)->Choice<@a>!Problem{return value;}
fn empty_error<@a>(pointer:i32^a)->Choice<@a>!Problem{return .err(Problem.Missing());}
fn read<@a>(pointer:i32^a,tag:i32)->i32!Problem{
 let local=relay(make(pointer,tag))!;
 local match {
  Choice.Empty()=>{return 3;},
  Choice.Value(value)=>{return value.*;}
 };
}
fn main()->i32!Problem{
 let number=17;
 var spare=1;
 let vacant=empty_error(spare^);
 spare=9;
 let answer=read(number^,1)!;
 return answer+spare-26;
}
