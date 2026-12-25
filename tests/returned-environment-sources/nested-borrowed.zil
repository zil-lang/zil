
fn make<@a>(pointer:i32^a)->#Fn^()->i32{
 let inner=move()=>pointer.*;
 return move()=>inner();
}
fn main()->i32{let value=41;let outer=make(value^);return outer()-41;}
