fn main() -> i32 {
    root: {
        let factor: i32 = 3;
        let a: (dyn Fn^(i32) -> i32)@root = (move (n: i32) => n * factor)@root;
        let b: (dyn Fn^(i32) -> i32)@root = ((n: i32) => n + 10)@root;
        var handlers: Vec<(dyn Fn^(i32) -> i32)@root> = Vec.new();
        handlers.push(a);
        handlers.push(b);
        if handlers[0](4) + handlers[1](4) != 26 { return 1; }
    }
    0
}
