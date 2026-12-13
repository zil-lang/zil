extern "C" fn putchar(code:i32)->i32;
fn child(value:i32)->(bool,i32){task_yield();return (true,value);}
fn worker(value:i32)->(bool,i32) contract{effects(suspend);resume(local)}{return task_await(child,value);}
fn drive(task:Task<(bool,i32)>~)->i32!std.task.TaskPollState{
    match task_poll(task)!{
        std.task.Poll.Pending()=>{unsafe{putchar(80);}return 0;},
        std.task.Poll.Ready(value)=>{if value.0 {unsafe{putchar(value.1+40);}} return 0;}
    }
}
fn main()->i32!std.task.TaskCreateError{
    var task=task_create(worker,42)!;drive(task~);drive(task~);drive(task~);
    task_poll_close(task~);task_finish_destroy(give task);return 0;
}
