import model
import storage

fn main() -> i32!model.Item {
    let value = storage.empty()
    store_push(value, model.lossy(90))!
    return 0
}
