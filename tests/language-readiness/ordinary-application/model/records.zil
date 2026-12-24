import std.owning_map;
import std.owning_hash_map;
extern "C" fn putchar(value:i32)->i32;
struct Lease {code:i32,}
impl Drop for Lease {fn drop(self~) {unsafe{putchar(self.code);}}}
pub struct Key {pub id:u32,}
pub struct Packet {data:Vec<u8>, lease:Lease, pub id:u32,}
impl owning_map.KeyEq for Key {fn same(self:Self^,other:Self^)->bool{return self.id==other.id;}}
impl owning_hash_map.KeyHash for Key {fn hash(self:Self^)->i64{return i64(self.id);}}
pub fn packet(id:u32)->Packet!() {
    let data=Vec.new();
    if !data.reserve(1) || !data.push(u8(id)) {return .err(());}
    return Packet{data:data,lease:Lease{code:i32(id)+45},id:id};
}
pub fn amount(packet:Packet^)->u32 {return packet.id;}
pub fn echo<T>(value:T)->T {return value;}
