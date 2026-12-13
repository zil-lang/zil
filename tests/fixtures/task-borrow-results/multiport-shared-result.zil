fn worker<@a,@b>(prefix:i32,scratch:i32^a,pointer:i32^b)->i32^b{
 let local=prefix
 task_yield()
 let observed=scratch.*
 return pointer
}
fn start<@a,@b>(scratch:i32^a,pointer:i32^b)->Task<i32^b,(i32^a,i32^b)>!TaskCreateError contract{result(give)}{
 return task_create(worker,7,scratch,pointer)
}
fn relay<@a,@b>(give task:Task<i32^b,(i32^a,i32^b)>)->Task<i32^b,(i32^a,i32^b)> contract{result(give)}{
 return give task
}
fn poll<@a,@b>(task:Task<i32^b,(i32^a,i32^b)>~)->Poll<i32^b>!TaskPollState{
 return task_poll(task)
}
fn main()->i32!TaskCreateError{
 var scratch=9
 let scratch_parent=scratch~
 var number=42
 let p=number~
 let q=p.*~
 let unrelated=5
 let ordinary=unrelated^
 let check=ordinary.*
 var task=relay(start(scratch_parent.*^,q.*^)!)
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
    scratch_parent.*=10
    let released=scratch_parent.*
    let observed=pointer.*
    q.*=43
    let changed=q.*
    let restored=p.*
    return observed+changed+restored-128+check-5+released-10
   }
  }},
  .err(_)=>{return 95}
 }
}
