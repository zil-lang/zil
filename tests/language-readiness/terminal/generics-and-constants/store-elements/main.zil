import api;
struct Key{n:i32,}
struct Value{n:i32,}
fn main()->i32{
    let pairs:Vec<(Key,Value)>=Vec.new();
    let copies:Vec<[Key;2]>=Vec.new();
    pairs.push((Key{n:17},Value{n:18})) match {
        .ok(_)=>{return 6;},
        .err(rejected)=>{if rejected.0.n!=17 || rejected.1.n!=18{return 7;}}
    };
    copies.push([Key{n:19},Key{n:20}]) match {
        .ok(_)=>{return 8;},
        .err(rejected)=>{if rejected[0].n!=19 || rejected[1].n!=20{return 9;}}
    };
    if pairs.reserve(-1) || copies.reserve(-1){return 10;}
    if pairs.len()!=0 || copies.len()!=0{return 11;}
    if !pairs.reserve(1){return 1;}
    if !copies.reserve(1){return 2;}
    if !api.push_pair::<Key,Value>(pairs,Key{n:7},Value{n:8}){return 3;}
    if !api.push_copies::<Key>(copies,Key{n:9}){return 4;}
    var basket=api.build::<Key,Value>(pairs,copies);
    let before=api.first::<Key,Value>(basket^).n;
    api.replace::<Key,Value>(basket~,Key{n:11});
    let copy=api.copy_at::<Key,Value>(basket^).n;
    api.pop_pair::<Key,Value>(basket~) match {Option.None()=>{return 5;},Option.Some(pair)=>{return before+copy+pair.1.n-26;}};
}
