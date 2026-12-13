extern "C" fn putchar(code:i32)->i32;
resource Token{code:i32}
impl Drop for Token{fn drop(self:Self){unsafe{putchar(.code);}}}
enum Fault{Stop}
fn failed()->i32!Fault{return Fault.Stop;}
fn child(give token:Token,value:i32)->i32 contract{effects(suspend);resume(local)}{
    task_yield();return value;
}
fn parent(give a:Token,give b:Token)->i32!Fault contract{effects(suspend);resume(local)}{
    return task_await(child,give a,failed()!);
}
fn main()->i32!std.task.TaskCreateError{
    let a=Token{code:65};let b=Token{code:66};var task=task_create(parent,give a,give b)!;
    task_poll(task~);task_poll(task~);task_request_cancel(task~);task_poll_close(task~);task_finish_destroy(give task);return 0;
}
