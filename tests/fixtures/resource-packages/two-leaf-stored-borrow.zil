struct Pair<@a,@b>{left:i32~a,right:i32~b,}
fn hold<@a,@b>(left:i32~a,right:i32~b)->Pair<@a, @b>{return Pair::<@a, @b>{left:left,right:right};}
fn bump<@a,@b>(pair:Pair<@a, @b>~){let left=pair.left;let right=pair.right;left.*=left.*+1;right.*=right.*+2;}
fn main()->i32{var left=20;var right=19;if true{var pair=hold(left~,right~);bump(pair~);}return left+right;}
