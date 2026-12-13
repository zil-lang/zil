import batch
import io
resource Ticket{code:i32}
impl Drop for Ticket{fn drop(self:Self){io.emit(.code)}}
pub fn run(stop:i64)->i32!bool{let ticket=Ticket{code:84};var total:i64=0;var event=(n:i64)->i64!bool=>{io.emit(69);if n==stop{return true}total+=n;return total};let result=batch.four(event~)!;if result!=20{return true}if total!=10{return true}io.emit(83);return 0}
