struct Affine {code:i32,}
impl !Send for Affine {}
impl Drop for Affine {fn drop(self~) {let _ = self.code;}}
fn worker(cell:Mutex<Affine>^)->i32 {let guard=mutex_lock(cell);mutex_unlock(guard);return 0;}
fn main()->i32!MutexCreateError {
    let value=Affine{code:7};
    let cell=mutex_create(value)!;
    return blocking(() => worker(cell^));
}
