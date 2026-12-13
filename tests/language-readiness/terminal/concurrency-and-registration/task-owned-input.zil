extern "C" fn putchar(code:i32)->i32;
resource Token { code:i32 }
impl Drop for Token { fn drop(self:Self) { unsafe { putchar(.code); } } }
fn worker(give token:Token, offset:i32)->i32 contract { effects(suspend); resume(local) } {
    let value=token.code+offset;
    task_yield();
    return value;
}
fn main()->i32!std.task.TaskCreateError {
    let input=Token{code:65};
    var task=task_create(worker,give input,0)!;
    // POLLS
    task_request_cancel(task~);
    task_poll_close(task~);
    task_poll_close(task~);
    task_finish_destroy(give task);
    return 0;
}
