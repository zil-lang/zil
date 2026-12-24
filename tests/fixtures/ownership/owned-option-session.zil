extern "C" fn getchar() -> i32;
extern "C" fn putchar(code: i32) -> i32;
fn read() -> i32 { unsafe { return getchar(); } }
fn emit(code: i32) { unsafe { putchar(code); } }

struct Mark { code: i32, }
impl Drop for Mark { fn drop(self~) { emit(self.code); } }

struct Leaf { mark: Mark, bytes: Vec<u8>, }

fn make_flat(fail: bool) -> Leaf!() {
    let mark = Mark { code: 65 };
    var bytes: Vec<u8> = Vec.new();
    if !bytes.reserve(1) { return .err(()); }
    if fail { return .err(()); }
    bytes.push(7u8);
    return Leaf { mark: mark, bytes: bytes };
}

struct SubscriptionSet { items: Vec<Leaf>, }
struct Session { subscriptions: SubscriptionSet, ready: bool, }

fn session() -> Session {
    var items: Vec<Leaf> = Vec.new();
    if items.reserve(1) {
        let bytes: Vec<u8> = Vec.new();
        items.push(Leaf { mark: Mark { code: 65 }, bytes: bytes });
    }
    return Session { subscriptions: SubscriptionSet { items: items }, ready: true };
}

enum MaybeSession { Empty, Some(Session), }

fn main() -> i32 {
    let input = read();
    emit(83);
    let value = if input == 49 { MaybeSession.Empty } else { MaybeSession.Some(session()) };
    emit(82);
    return 0;
}
