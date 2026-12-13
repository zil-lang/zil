extern "C" fn putchar(code:i32)->i32;
resource Token{code:i32}
impl Drop for Token{fn drop(self:Self){unsafe{putchar(.code);}}}
fn worker(value:i32)->i32{let token=Token{code:65};return value;}
fn main()->i32!std.task.TaskCreateError {
    worker(0);
    var task=task_create(worker,0)!;
    task_poll(task~);
    task_poll_close(task~);
    task_finish_destroy(give task);
    return 0;
}
