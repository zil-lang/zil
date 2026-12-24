extern "C" fn putchar(code:i32)->i32;

pub enum Error { Failed, }

pub struct Mark { code:i32, }
impl Drop for Mark {
    fn drop(self~) { unsafe { putchar(self.code); } }
}

pub fn marker(code:i32)->Mark => Mark { code:code };
pub fn emit(code:i32) { unsafe { putchar(code); } }

pub struct Item {
    lead:u8,
    mark:Mark,
    wide:i64,
}

pub fn item(code:i32)->Item => Item { lead:u8(1), mark:marker(code), wide:7 };
pub fn score(store:Vec<Item>)->i32 {
    let view=store.at(0);
    return i32(view.wide);
}
