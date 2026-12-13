fn worker<@a,@b>(prefix:i32,scratch:i32^a,pointer:i32^b)->i32^b{
 task_yield()
 let observed=scratch.*
 return pointer
}
fn attempt<@a,@b>(scratch:i32~a,pointer:i32~b)->i32{
 let created=task_create(worker,3,scratch.*^,pointer.*^)
 match created{
  .ok(task)=>{
   var owner=give task
   task_request_cancel(owner~)
   match task_poll_close(owner~){Poll.Pending()=>{return 1},Poll.Ready(_)=>{}}
   task_finish_destroy(give owner)
   scratch.*=9
   pointer.*=7
   return 0
  },
  .err(_)=>{
   scratch.*=9
   pointer.*=7
   return 0
  }
 }
}
fn main()->i32{
 var scratch=0
 var number=0
 let answer=attempt(scratch~,number~)
 return answer+number-7+scratch-9
}
