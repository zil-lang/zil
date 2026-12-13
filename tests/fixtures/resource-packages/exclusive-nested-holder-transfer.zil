resource Mark { code: i32 }
package Holder<@a> { manages mark: Mark; pointer: i32~a }
package Outer<@a> { child: Holder<@a> }

fn wrap<@a>(pointer: i32~a) -> Outer<@a> {
    var holder = Holder::<@a> { mark: Mark { code: 1 }, pointer: pointer }
    return Outer::<@a> { child: holder }
}

fn main() -> i32 {
    var number = 0
    var outer = wrap(number~)
    outer.child.pointer.* = 3
    if number == 3 { return 0 }
    return 1
}
