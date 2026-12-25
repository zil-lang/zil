import portable;
pub struct Mark{pub code:i32,}
impl Drop for Mark{fn drop(self~){portable.emit(self.code);}}
pub struct Leaf{mark:Mark,bytes:Vec<u8>,}
pub struct Items{values:Vec<Leaf>,}
pub struct Session{subscriptions:Items,nodes:Items,pub ready:bool,}
pub struct Fault{partial:Items,note:Mark,}
pub fn leaf(mark:Mark,bytes:Vec<u8>)->Leaf{
    return Leaf{mark:mark,bytes:bytes};
}
pub fn items(values:Vec<Leaf>)->Items{return Items{values:values};}
pub fn failure(partial:Items)->Fault{return Fault{partial:partial,note:Mark{code:69}};}
pub fn complete(subscriptions:Items,nodes:Items)->Session{
    return Session{subscriptions:subscriptions,nodes:nodes,ready:true};
}
