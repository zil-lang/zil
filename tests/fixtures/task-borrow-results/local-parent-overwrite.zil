fn worker<@a>(pointer:i32^a)->i32^a{
 task_yield()
 return pointer
}
fn attempt<@a>(first:i32~a,second:i32~a,flag:bool)->i32{
 var input=first.*^
 input=second.*^
 let before=first.*
 first.*=before+1
 let selected=input.*
 let created=task_create(worker,input)
 match created{
  .ok(task)=>{
   var owner=give task
   task_request_cancel(owner~)
   match task_poll_close(owner~){Poll.Pending()=>{return 91},Poll.Ready(_)=>{}}
   task_finish_destroy(give owner)
  },
  .err(_)=>{}
 }
 let observed=input.*
 first.*=first.*+1
 second.*=second.*+1
 return selected+observed
}
fn main()->i32{
 var left=4
 var right=9
 let first=attempt(left~,right~,true)
 let second=attempt(left~,right~,false)
 return first+second+left+right-57
}
