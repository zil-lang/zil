fn worker<@a>(pointer:i32^a)->i32^a{
 task_yield()
 return pointer
}
fn attempt<@a>(parent:i32~a)->i32{
 let created=task_create(worker,parent.*^)
 match created{
  .ok(task)=>{
   var owner=give task
   task_request_cancel(owner~)
   match task_poll_close(owner~){Poll.Pending()=>{return 90},Poll.Ready(_)=>{}}
   task_finish_destroy(give owner)
   return 91
  },
  .err(_)=>{
   let before=parent.*
   parent.*=before+1
   let renewed=parent.*^
   return renewed.*-before-1
  }
 }
}
fn main()->i32{
 var number=42
 let answer=attempt(number~)
 return answer+number-43
}
