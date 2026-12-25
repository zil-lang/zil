import common.io as io;
pub struct Tracked { pub code:i32, }
impl Drop for Tracked {
    fn drop(self~) { io.emit(self.code); }
}
