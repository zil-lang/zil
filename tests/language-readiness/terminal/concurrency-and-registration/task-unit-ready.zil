extern "C" fn putchar(code:i32)->i32;
fn child(){}
fn worker() contract{effects(suspend);resume(local)}{task_await(child);task_yield();}
fn drive(task:Task<void>~)->i32!std.task.TaskPollState{
    match task_poll(task)!{
        std.task.Poll.Pending()=>{unsafe{putchar(80);}return 0;},
        std.task.Poll.Ready(unit)=>{unsafe{putchar(82);}return 0;}
    }
}
fn main()->i32!std.task.TaskCreateError{
    child();var task=task_create(worker)!;drive(task~);drive(task~);drive(task~);
    task_poll_close(task~);task_finish_destroy(give task);return 0;
}
