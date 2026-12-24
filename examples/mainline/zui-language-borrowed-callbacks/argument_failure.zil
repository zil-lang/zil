import model;

fn consume(value: model.Item!model.Fault, later: i32) -> i32!model.Fault {
    let item = value!;
    return item.code + later;
}

fn fail() -> i32!model.Fault {
    let item = model.make(66, true)!;
    return item.code;
}

fn main() -> i32!model.Fault { return consume(model.make(65, false), fail()!)!; }
