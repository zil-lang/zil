import io;
import events;
struct Token { code: i32, }
impl Drop for Token { fn drop(self~) { io.emit(self.code); } }
struct Group { first: Token, second: Token, third: Token, count: i32 = 0, }
fn make() -> Group { return Group { first: Token { code: 65 }, second: Token { code: 66 }, third: Token { code: 67 } }; }
fn relay(group: Group) -> Group { return group; }
fn keep(token: Token, n: i32) -> Token { return token; }
fn combine(token: Token, old: Token, n: i32) -> Token { return token; }
fn conditional(yes: bool) {
    var group = make();
    if yes { let old = group.first; }
    group.first = Token { code: 68 };
}
fn exercise(stage: i32) -> i32!events.Fault {
    let outer = Token { code: 90 };
    var group = make();
    if stage == 0 { group.first = Token { code: 68 + events.prepare(stage, 0)! }; }
    if stage == 1 { group.first = keep(Token { code: 68 }, events.prepare(stage, 1)!); }
    if stage == 2 { group.first = keep(group.first, events.prepare(stage, 2)!); }
    if stage == 3 { group.first = Token { code: 68 }; }
    if stage == 4 {
        let a = group.first;
        let b = group.second;
        group.first = b;
        group.second = a;
        let moved = relay(group);
        return moved.count;
    }
    if stage == 5 {
        let a = group.first;
        let b = group.second;
        let c = group.third;
        group.count = 1;
        return group.count - 1;
    }
    if stage == 7 {
        for i in 0..3 {
            let old = group.first;
            group.first = Token { code: old.code + 1 };
        }
    }
    if stage == 8 { group.first = keep(group.first, 0); }
    if stage == 9 { group.first = combine(Token { code: 68 }, group.first, events.prepare(stage, 9)!); }
    return 0;
}
fn main() -> i32!events.Fault {
    let command = io.read();
    if command == 54 { conditional(true); conditional(false); return 0; }
    return exercise(command - 48);
}
