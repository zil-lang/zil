extern "C" fn putchar(code:i32)->i32;

pub enum Error { Allocate, Logical, }
pub struct Mark { code:i32, }
impl Drop for Mark { fn drop(self~) { unsafe { putchar(self.code); } } }

pub fn marker(code:i32)->Mark => Mark { code:code };
pub fn emit(code:i32) { unsafe { putchar(code); } }

pub struct Item { lead:u8, mark:Mark, wide:i64, }
pub struct Other { mark:Mark, count:i32, }
pub fn item(code:i32)->Item => Item { lead:u8(3), mark:marker(code), wide:123456789 };
pub fn other(code:i32)->Other => Other { mark:marker(code), count:7 };

pub fn score_first(s:Vec<Item>)->bool {
    let a=s.at(0);let b=s.at(1);
    return a.lead==u8(3) && a.wide==123456789 && b.wide==123456789;
}
pub fn score_second(s:Vec<Other>)->bool {
    let a=s.at(0);let b=s.at(1);
    return a.count==7 && b.count==7;
}
