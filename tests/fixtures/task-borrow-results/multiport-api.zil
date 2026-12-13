fn worker<@a,@b>(prefix:i32,scratch:i32^a,pointer:i32^b)->i32^b{
 let local=prefix
 task_yield()
 let observed=scratch.*
 return pointer
}
pub fn start<@a,@b>(scratch:i32^a,pointer:i32^b)->Task<i32^b,(i32^a,i32^b)>!TaskCreateError contract{result(give)}{
 return task_create(worker,7,scratch,pointer)
}
pub fn relay<@a,@b>(give task:Task<i32^b,(i32^a,i32^b)>)->Task<i32^b,(i32^a,i32^b)> contract{result(give)}{
 return give task
}
pub fn poll<@a,@b>(task:Task<i32^b,(i32^a,i32^b)>~)->Poll<i32^b>!TaskPollState{
 return task_poll(task)
}
