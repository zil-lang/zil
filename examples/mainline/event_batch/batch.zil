pub fn four<F:FnMut(i64)->i64!bool>(f:F~)->i64!bool{let a=f(1)!;let b=f(2)!;let c=f(3)!;let d=f(4)!;return a+b+c+d}
