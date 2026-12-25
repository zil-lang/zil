pub struct Basket<K:Copy,V:Copy>{
    pairs:Vec<(K,V)>,
    copies:Vec<[K;2]>,
}
pub fn push_pair<K:Copy,V:Copy>(items:Vec<(K,V)>,key:K,value:V)->bool{
    items.push((key,value)) match {.ok(_)=>{return true;},.err(_)=>{return false;}};
}
pub fn push_copies<K:Copy>(items:Vec<[K;2]>,value:K)->bool{
    items.push([value,value]) match {.ok(_)=>{return true;},.err(_)=>{return false;}};
}
pub fn first<K:Copy,V:Copy>(basket:Basket<K,V>^)->K{
    let pair=basket.pairs.at(0).*;
    return pair.0;
}
pub fn replace<K:Copy,V:Copy>(basket:Basket<K,V>~,value:K){
    let window=basket.copies.at_mut(0);
    window.*=[value,value];
}
pub fn pop_pair<K:Copy,V:Copy>(basket:Basket<K,V>~)->Option<(K,V)>{
    basket.pairs.pop() match {.ok(pair)=>{return Option::<(K,V)>.Some(pair);},.err(_)=>{return Option::<(K,V)>.None();}};
}
pub fn build<K:Copy,V:Copy>(pairs:Vec<(K,V)>,copies:Vec<[K;2]>)->Basket<K,V>{
    return Basket::<K,V>{pairs:pairs,copies:copies};
}
pub fn copy_at<K:Copy,V:Copy>(basket:Basket<K,V>^)->K{
    return (basket.copies.at(0).*)[0];
}
