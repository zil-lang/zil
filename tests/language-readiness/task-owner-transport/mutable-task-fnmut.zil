fn worker(input:i32~)->i32 {input.*+=5;task_yield();return input.*;}
fn keep<@a>(give original:Task<i32,i32~a>)->impl FnMut()->i32 {
 var task=give original;
 return move()->i32=>{
  match task_poll(task~){
   .ok(p)=>{match p{Poll.Pending()=>{return -1;},Poll.Ready(value)=>{return value;}}},
   .err(_)=>{return -2;}
  }
 };
}
fn drive_callback<@a>(give original:Task<i32,i32~a>)->i32 {
 var callback=keep(give original);if callback()!=-1{return 91;}return callback();
}
fn main()->i32!TaskCreateError {
 var number=37;let original=task_create(worker,number~)!;let answer=drive_callback(give original);
 if number!=42{return 92;}number=9;return answer-42;
}
