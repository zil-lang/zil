fn worker(input:i32~)->i32 {input.*+=5;task_yield();return input.*;}
fn drive<@a>(give original:Task<i32,i32~a>)->i32 {
 var task=give original;var answer=0;
 loop {match task_poll(task~){.ok(p)=>{match p{Poll.Pending()=>{continue;},Poll.Ready(value)=>{answer=value;break;}}},.err(_)=>{break;}}}
 task_request_cancel(task~);
 loop {match task_poll_close(task~){Poll.Pending()=>{continue;},Poll.Ready(_)=>{break;}}}
 task_finish_destroy(give task);return answer;
}
fn keep<@a>(give original:Task<i32,i32~a>)->impl FnOnce()->Managed<Task<i32,i32~a>> {
 return move()=>give original;
}
fn main()->i32!TaskCreateError {
 var number=37;let original=task_create(worker,number~)!;
 let callback=keep(give original);let restored=callback();let answer=drive(give restored);
 if number!=42{return 91;}number=9;return answer-42;
}
