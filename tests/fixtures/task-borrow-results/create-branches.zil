fn worker<@a>(pointer:i32^a)->i32^a{
 task_yield()
 return pointer
}
fn attempt<@a>(pointer:i32~a)->i32{
 let created=task_create(worker,pointer.*^)
 match created{
  .ok(task)=>{
   var owner=give task
   task_request_cancel(owner~)
   match task_poll_close(owner~){Poll.Pending()=>{return 1},Poll.Ready(_)=>{}}
   task_finish_destroy(give owner)
   pointer.*=7
   return 0
  },
  .err(_)=>{
   pointer.*=7
   return 0
  }
 }
}
fn main()->i32{
 var number=0
 let answer=attempt(number~)
 return answer+number-7
}
