extern "C" fn putchar(code: i32) -> i32;
trait Read { fn read(self: Self^) -> i32; }
struct Token { code: i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }
struct Item { mark: Token, pub n: i32, }
struct A { mark: Token, pub n: i32, }
struct B { items: Vec<Item>, pub n: i32, }
impl Read for A { fn read(self: Self^) -> i32 { return self.n; } }
impl Read for B { fn read(self: Self^) -> i32 { return self.n; } }
fn first() -> i32!DynCreateError {
    let owner = box_new::<dyn Read>(A { mark: Token { code: 65 }, n: 19 })!;
    return consume(owner);
}
fn second() -> i32!DynCreateError {
    var items: Vec<Item> = Vec.new();
    items.reserve(2);
    items.push(Item { mark: Token { code: 66 }, n: 2 });
    items.push(Item { mark: Token { code: 67 }, n: 3 });
    let owner = box_new::<dyn Read>(B { items: items, n: 23 })!;
    return consume(owner);
}
fn consume(owner: Box<dyn Read>) -> i32 { return owner.read(); }
fn run() -> i32!DynCreateError { return first()! + second()!; }
fn main() -> i32 {
    let result = run();
    result match { .ok(value) => { return value; }, .err(_) => { return 99; } };
}
