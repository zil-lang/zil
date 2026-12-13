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
fn main()->i32!TaskCreateError{
 var number=42
 let p=number~
 let q=p.*~
 let unrelated=5
 let ordinary=unrelated^
 let check=ordinary.*
 var task=relay(start(q.*^)!)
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
    let observed=pointer.*
    q.*=43
    let changed=q.*
    let restored=p.*
    return observed+changed+restored-128+check-5
   }
  }},
  .err(_)=>{return 95}
 }
}
