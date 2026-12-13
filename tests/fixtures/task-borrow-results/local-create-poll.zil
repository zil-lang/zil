fn worker<@worker_bound>(pointer:i32^worker_bound)->i32^worker_bound{
 let local=7
 task_yield()
 return pointer
}
fn attempt<@a>(parent:i32~a)->i32{
 let input=parent.*^
 let created=task_create(worker,input)
 match created{
  .ok(task)=>{
   var owner=give task
   match task_poll(owner~){
    .ok(value)=>{match value{Poll.Pending()=>{},Poll.Ready(_)=>{return 81}}},
    .err(_)=>{return 82}
   }
   match task_poll(owner~){
    .ok(value)=>{match value{
     Poll.Pending()=>{return 83},
     Poll.Ready(pointer)=>{
      match task_poll_close(owner~){Poll.Pending()=>{return 84},Poll.Ready(_)=>{}}
      task_finish_destroy(give owner)
      let before=input.*
      let observed=pointer.*
      parent.*=before+1
      return observed-before
     }
    }},
    .err(_)=>{return 85}
   }
  },
  .err(_)=>{
   let before=input.*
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
