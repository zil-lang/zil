fn worker<@a>(pointer:i32^a)->i32^a{
 let local=7
 task_yield()
 return pointer
}
pub fn start<@a>(pointer:i32^a)->Task<i32^a,i32^a>!TaskCreateError contract{result(give)}{
 return task_create(worker,pointer)
}
pub fn relay<@a>(give task:Task<i32^a,i32^a>)->Task<i32^a,i32^a> contract{result(give)}{
 return give task
}
pub fn poll<@a>(task:Task<i32^a,i32^a>~)->Poll<i32^a>!TaskPollState{
 return task_poll(task)
}
