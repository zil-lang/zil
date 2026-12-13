extern "C" fn putchar(code:i32)->i32;
fn worker(value:bool)->bool{task_yield();return value;}
fn drive(task:Task<bool>~)->i32!std.task.TaskPollState{
    match task_poll(task)!{
        std.task.Poll.Pending()=>{unsafe{putchar(80);}return 0;},
        std.task.Poll.Ready(value)=>{if value {unsafe{putchar(84);}} else {unsafe{putchar(70);}} return 0;}
    }
}
fn main()->i32!std.task.TaskCreateError{
    var task=task_create(worker,true)!;drive(task~);drive(task~);drive(task~);
    task_poll_close(task~);task_finish_destroy(give task);return 0;
}
