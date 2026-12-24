struct P { data:Vec<u8>, n:i32, }
enum E { Pair(i32,i32), None, }
enum Single { Data(i32), }
fn inspect(value:Option<P>^)->i32 {
  value.* match {
    Option.Some(payload^)=>{return payload.n;},
    Option.None()=>{return 0;}
  };
}
fn mutate(value:E~)->i32 {
  value.* match {
    E.Pair(left~,right~)=>{left.*+=right.*;return left.*;},
    E.None()=>{return 0;}
  };
}
fn selected(value:Single^)->i32^ {
  value.* match { Single.Data(payload^)=>{return payload;} };
}
fn result()->i32 {
  let (first~,second)=(20,22);
  first.*+=second;
  if first.*!=42 {return 1;}
  var pair=E.Pair(20,22);
  if mutate(pair~)!=42 {return 2;}
  let owner:P?=Option.Some(P{data:Vec.new(),n:42});
  if inspect(owner^)!=42 {return 3;}
  var single=Single.Data(42);
  let payload=selected(single^);
  let observed=payload.*;
  single=Single.Data(7);
  return observed;
}
