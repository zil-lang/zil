import common.model as model;
pub struct WorkItem {
    ticket:model.Ticket,
    data:Vec<u8>,
    pub code:i32,
}
pub fn make_generated(stop:bool)->WorkItem!() {
    let ticket=model.Ticket{code:70};
    let data=Vec.new();
    if stop { return (); }
    if !data.reserve(1) || !data.push(u8(88)) { return (); }
    return WorkItem{ticket:ticket,data:data,code:88};
}
pub fn check_generated(item:WorkItem)->i32 {
    if item.data.len()!=1 || item.code!=88 { return 9; }
    let view=item.data.as_slice();
    if view[0]!=u8(88) { return 8; }
    return 0;
}
