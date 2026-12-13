struct Holder<@a> { pointer:i32^a }
fn hold<@a>(pointer:i32^a)->Holder<@a> {
    return Holder::<@a>{pointer:pointer};
}
fn bump(first:i32, second:i32)->i32 {
    let value = first+second;
    let holder = hold(value^);
    return holder.pointer.*+1;
}
fn worker(x:i32)->i32 { task_yield(); return x; }
fn main()->i32!TaskCreateError {
    let base = 31;
    let computed = bump(30, 1);
    var task = task_create(worker, computed)!;
    task_request_cancel(task~);
    match task_poll_close(task~) {
        Poll.Pending() => {return 99;},
        Poll.Ready(_) => {}
    }
    task_finish_destroy(give task);
    if computed==32 {return 0;}
    return 95;
}
