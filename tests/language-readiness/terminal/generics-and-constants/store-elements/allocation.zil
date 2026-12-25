fn main()->i32{
    let pairs:Vec<(i32,bool)>=Vec.new();
    let copies:Vec<[i32;2]>=Vec.new();
    if !pairs.reserve(1){return 10;}
    if !copies.reserve(1){return 20;}
    pairs.push((7,true)) match {.err(_)=>{return 30;},.ok(_)=>{}};
    copies.push([8,9]) match {.err(_)=>{return 40;},.ok(_)=>{}};
    return (pairs.at(0).*).0+(copies.at(0).*)[0]-15;
}
