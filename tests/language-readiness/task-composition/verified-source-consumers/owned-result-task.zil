extern "C" fn putchar(code:i32)->i32;
resource Token { code:i32 }
impl Drop for Token { fn drop(self:Self) { unsafe { putchar(.code); } } }
enum Failure { Stopped }
fn worker(give token:Token,stop:bool)->Token!Failure contract { result(give); } {
    task_yield();
    if stop { return Failure.Stopped; }
    return give token;
}
fn drive(task:Task<Managed<Token>!Failure>~)->i32!TaskPollState {
    match task_poll(task)! {
        std.task.Poll.Pending()=>{unsafe{putchar(80);}return 0;},
        std.task.Poll.Ready(result)=>{
            match result {
                .ok(value)=>{unsafe{putchar(82);}return value.code;},
                .err(_)=>{unsafe{putchar(69);}return 0;}
            }
        }
    }
}
fn main()->i32!TaskCreateError {
    let input=Token{code:65};
    var task=task_create(worker,give input,false)!;
    drive(task~);
    drive(task~);
    task_request_cancel(task~);
    task_poll_close(task~);
    task_finish_destroy(give task);
    return 0;
}
