resource R{code:i32}
package P{manages owner:R;n:i32}
fn reset(target:P~){target.owner=R{code:66};target.n=42}
fn fresh(input:P)->R contract{result(create)}{
    var packet=input;
    reset(packet~);
    return give packet.owner
}
fn main()->i32{let owner=fresh(P{owner:R{code:65},n:0});return owner.code-24}
