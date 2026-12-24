import model;
import storage;
import inspection;

extern "C" fn getchar() -> i32;

fn main() -> i32!model.Fault {
    var count: i32 = 0;
    var index: i32 = 0;
    unsafe { count = getchar() - 48; index = getchar() - 48; }
    if count < 0 || count > 4 || index < 0 || index >= count {
        if count == 0 && index == 0 { model.emit(45); return 0; }
        return 9;
    }
    let items = storage.empty();
    storage.fill(items, count)!;
    let view = items.at(i64(index));
    let code = inspection.code(view);
    let expected = count * 65 + count * (count - 1) / 2;
    if code != 65 + index || inspection.sum(items) != expected { return 90; }
    model.emit(code + 32);
    // All uses of the original window ended before reserve.
    if !items.reserve(i64(count + 2)) {
        if inspection.sum(items) != expected { return 91; }
        return .err(model.Fault.Memory);
    }
    if inspection.code(items.at(i64(index))) != code || inspection.sum(items) != expected {
        return 92;
    }
    return 0;
}
