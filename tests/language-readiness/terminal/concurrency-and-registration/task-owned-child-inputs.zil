extern "C" fn putchar(code:i32)->i32;
resource Token {code:i32}
impl Drop for Token {fn drop(self:Self){unsafe{putchar(.code);}}}
fn stamp(code:i32)->i32 {unsafe{return putchar(code);}}
fn child(give a:Token,give b:Token,value:i32)->i32 contract {effects(suspend); resume(local)} {
    stamp(74);
    task_yield();task_yield();return value;
}
fn parent(give a:Token,give b:Token)->i32 contract {effects(suspend); resume(local)} {
    return task_await(child,give a,give b,stamp(73));
}
fn main()->i32!std.task.TaskCreateError {
    let a=Token{code:65};let b=Token{code:66};
    var task=task_create(parent,give a,give b)!;
    // POLLS
    task_request_cancel(task~);task_poll_close(task~);task_finish_destroy(give task);
    return 0;
}
