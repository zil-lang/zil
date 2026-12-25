import portable;

struct Ticket { code: i32, }
impl Drop for Ticket { fn drop(self~) { portable.emit(self.code); } }
struct Item { ticket: Ticket, value: i32, }
struct Bag { items: Vec<Item>, side: Ticket, counter: i32, }

pub fn active(label: i32) -> #Fn~(i32) -> i32 {
    portable.emit(78);
    portable.emit(label);
    let items: Vec<Item> = Vec.new();
    var bag = Bag { items: items, side: Ticket { code: label + 32 }, counter: 0 };
    return move (step: i32) => {
        let prior = bag.items.len();
        if !bag.items.reserve(prior + 1) { return -1; }
        bag.items.push(Item {
            ticket: Ticket { code: bag.side.code - 48 }, value: i32(prior + 1)
        });
        bag.counter += 1;
        portable.emit(bag.side.code - 32);
        return bag.counter + step;
    };
}
