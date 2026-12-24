extern "C" fn putchar(code:i32)->i32;
enum Choice<T>{None,Some(T),}
fn cleanup(){trust{putchar(69);}}
fn mark()->i32{trust{putchar(66);}return 0;}
fn run<F:Fn^()->i32>(f:F)->i32!Choice<i32>{f();let value:i32!Choice<i32>=(7);f();return value;}
fn main()->i32!Choice<i32>{trust{putchar(65);}defer{cleanup();}let f=()->i32=>mark();let value=run(f)!;trust{putchar(68);putchar(48+value);}return value-7;}
