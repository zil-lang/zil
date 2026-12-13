resource R{code:i32}
package P{manages owner:R;n:i32}
fn reset(target:P~)->i32{target.*=P{owner:R{code:66},n:42};return 7}
fn main()->i32{var packet=P{owner:R{code:65},n:0};let seen=reset(packet~);let next=packet~;let current=next.owner;return next.n+current.code-seen-59}
