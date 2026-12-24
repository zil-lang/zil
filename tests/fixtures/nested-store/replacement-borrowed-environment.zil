extern "C" fn putchar(n: i32) -> i32;
struct Token { code: i32, }
impl Drop for Token { fn drop(self~) { unsafe { putchar(self.code); } } }

fn make(value: i32^) -> #Fn^() -> i32 { return move () => value.*; }
struct Packet { owner: Token, n: i32, }
fn replace(packet: Packet~, next: Token) { packet.owner = next; }

fn main() -> i32 {
    let expected = 42;
    let read = make(expected^);
    var packet = Packet { owner: Token { code: 65 }, n: 42 };
    replace(packet~, Token { code: 66 });
    return packet.n + read() - 84;
}
