import portable;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { portable.emit(self.code); } }
struct Item { ticket: Ticket, value: i32, }
struct Bag { items: Vec<Item>, side: Ticket, }

pub fn observer() -> #Fn^() -> i32 {
    let items: Vec<Item> = Vec.new();
    let child = move () => { return i32(items.len()); };
    return move () => { return child(); };
}

pub fn active(label: i32) -> #Fn~([u8]~) -> i32 {
    let items: Vec<Item> = Vec.new();
    let bag = Bag { items: items, side: Ticket { code: label + 32 } };
    return move (values: [u8]~) => {
        let prior = bag.items.len();
        if !bag.items.reserve(prior + 1) { return -1; }
        bag.items.push(Item {
            ticket: Ticket { code: bag.side.code - 48 }, value: i32(prior + 1)
        });
        var at: i64 = 0;
        while at < values.len() {
            values[at] += 1u8;
            at += 1;
        }
        portable.emit(bag.side.code - 32);
        return i32(bag.items.len());
    };
}

pub fn once(label: i32) -> #Fn() -> i32 {
    let ticket = Ticket { code: label + 32 };
    let items: Vec<Item> = Vec.new();
    return move () => {
        portable.emit(ticket.code - 32);
        if !items.reserve(1) { return -1; }
        let local = items;
        portable.emit(74);
        if !local.reserve(2) { return -1; }
        local.push(Item {
            ticket: Ticket { code: ticket.code - 48 }, value: 1
        });
        return i32(local.len());
    };
}
