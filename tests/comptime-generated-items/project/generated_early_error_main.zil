import std.syntax as syntax;
import generators as gen;

#emit gen.fallible(syntax.export("make_generated"),syntax.export("check_generated"));
fn main()->i32!() {
    let item=make_generated(true)!;
    return check_generated(item);
}
