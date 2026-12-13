fn worker<@a>(input:i32~a)->i32 {input.*+=5;task_yield();return input.*;}
fn drive<@a>(give original:Task<i32,i32~a>)->i32 {
 var task=give original;var answer=0;
 loop {match task_poll(task~){.ok(p)=>{match p{Poll.Pending()=>{continue;},Poll.Ready(value)=>{answer=value;break;}}},.err(_)=>{break;}}}
 task_request_cancel(task~);
 loop {match task_poll_close(task~){Poll.Pending()=>{continue;},Poll.Ready(_)=>{break;}}}
 task_finish_destroy(give task);return answer;
}
fn keep<@a>(give original:Task<i32,i32~a>,give second:Task<i32,i32~a>)->impl FnOnce()->i32 {
 return move()=>drive(give original)+drive(give second);
}
fn pair<@a>(first:i32~a,second:i32~a)->i32!TaskCreateError {
 let original=task_create(worker::<@a>,first)!;
 let otherTask=task_create(worker::<@a>,second)!;
 let callback=keep(give original,give otherTask);return callback();
}
fn main()->i32!TaskCreateError {
 var number=37;var other=41;let answer=pair(number~,other~)!;
 if number!=42{return 91;}number=9;if other!=46{return 92;}return answer-88;
}
