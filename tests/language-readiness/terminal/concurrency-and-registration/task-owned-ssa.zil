extern "C" fn putchar(code:i32)->i32;
resource Token { code:i32 }
impl Drop for Token {fn drop(self:Self){unsafe{putchar(.code);}}}
fn child(x:i32)->i32 { task_yield(); return x; }
fn worker(give token:Token)->i32 contract { effects(suspend); resume(local) } {
    let prepared=(give token,task_await(child,42));
    return prepared.1;
}
fn main()->i32!std.task.TaskCreateError {
    let input=Token{code:65};
    var task=task_create(worker,give input)!;
    // POLLS
    task_request_cancel(task~);
    task_poll_close(task~);
    task_finish_destroy(give task);
    return 0;
}
