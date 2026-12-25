enum Maybe<@a>{Value(i32^a),Vacant,}
fn empty<@a>(value:i32^a)->Maybe<@a>{return Maybe::<@a>.Vacant();}
fn main()->i32{
 var number=1;
 let slot=empty(number^);
 number=9;
 slot match {
  Maybe.Value(pointer)=>{return pointer.*;},
  Maybe.Vacant()=>{return number-9;}
 };
}
