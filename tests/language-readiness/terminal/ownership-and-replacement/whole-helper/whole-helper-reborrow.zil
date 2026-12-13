resource R{code:i32}
package P{manages owner:R;n:i32}
fn reset(target:P~){target.*=P{owner:R{code:66},n:42}}
fn main()->i32{
    var packet=P{owner:R{code:65},n:0};
    reset(packet~);
    let next=packet~;
    let current=next.owner;
    return next.n+current.code-66
}
