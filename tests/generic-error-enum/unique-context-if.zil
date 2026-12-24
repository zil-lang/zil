enum Choice<T>{None,Some(T),}
fn run<F:Fn^()->i32>(f:F)->i32!Choice<i32>{return if f()!=0{.err(Choice.None)}else{.err(Choice.None)};}
fn main()->i32{let f=()->i32=>1;_ = run(f);return 0;}
