extern "C" fn host_register(cb: extern "C" fn(c_handle, i32) -> i64, ctx: c_handle) -> c_handle;
extern "C" fn host_close(token: c_handle);
extern "C" fn host_pump(value: i32) -> i32;

struct Subscription { token: c_handle, }
impl Drop for Subscription { fn drop(self~) { unsafe { host_close(self.token); } } }

fn on_event(context: c_handle, value: i32) -> i64 { return i64(value + 1); }
fn listen() -> Subscription { unsafe { return Subscription { token: host_register(c_callback(on_event), c_null()) }; } }
fn main() -> i32 {
    let subscription = listen();
    unsafe { return host_pump(41) - 42; }
}
