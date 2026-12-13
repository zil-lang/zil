fn worker<@a>(pointer:i32^a)->i32^a{
 let local=7
 task_yield()
 return pointer
}
fn start<@a>(pointer:i32^a)->Task<i32^a,i32^a>!TaskCreateError contract{result(give)}{
 return task_create(worker,pointer)
}
fn relay<@a>(give task:Task<i32^a,i32^a>)->Task<i32^a,i32^a> contract{result(give)}{
 return give task
}
fn poll<@a>(task:Task<i32^a,i32^a>~)->Poll<i32^a>!TaskPollState{
 return task_poll(task)
}
fn touch<@a>(task:Task<i32^a,i32^a>~,target:i32~){
 target.*=7
}
fn main()->i32!TaskCreateError{
 var number=42
 var unrelated=5
 let ordinary=unrelated^
 let check=ordinary.*
 var task=relay(start(number^)!)
 touch(task~,unrelated~)
 match poll(task~){
  .ok(value)=>{match value{Poll.Pending()=>{},Poll.Ready(_)=>{return 91}}},
  .err(_)=>{return 92}
 }
 match poll(task~){
  .ok(value)=>{match value{
   Poll.Pending()=>{return 93},
   Poll.Ready(pointer)=>{
    match task_poll_close(task~){Poll.Pending()=>{return 94},Poll.Ready(_)=>{}}
    task_finish_destroy(give task)
    return pointer.*-42+check-5
   }
  }},
  .err(_)=>{return 95}
 }
}
