struct R { code: i32, }
impl Drop for R { fn drop(self~) {} }
struct P { r: R, n: i32, }
fn empty() -> Vec<P> { return Vec.new(); }
fn read(p: i32^) -> i32 { return p.*; }
fn main() -> i32 {
    var s = empty();
    s.reserve(1);
    s.push(P { r: R { code: 1 }, n: 7 });
    let item = s.at(0);
    let p = item.n^;
    var outer = () -> i32 => {
        let t = go read(p);
        s.reserve(4);
        return t.wait();
    };
    return outer();
}
