fn worker<@a>(input:i32~a)->i32 {input.*+=5;task_yield();return input.*;}
fn drive<@a>(give original:Task<i32,i32~a>)->i32 {
 var task=give original;var answer=0;
 loop {match task_poll(task~){.ok(p)=>{match p{Poll.Pending()=>{continue;},Poll.Ready(value)=>{answer=value;break;}}},.err(_)=>{break;}}}
 task_request_cancel(task~);
 loop {match task_poll_close(task~){Poll.Pending()=>{continue;},Poll.Ready(_)=>{break;}}}
 task_finish_destroy(give task);return answer;
}
fn keep<@a>(give original:Task<i32,i32~a>,give second:Task<i32,i32~a>)->impl FnOnce()->Managed<Task<i32,i32~a>> {
 return move()=>{drive(give original);return give second;};
}
fn pair<@a>(first:i32~a,second_input:i32~a)->Managed<Task<i32,i32~a>>!TaskCreateError {
 let original=task_create(worker::<@a>,first)!;
 let second=task_create(worker::<@a>,second_input)!;
 let callback=keep(give original,give second);let restored=callback();return give restored;
}
fn main()->i32!TaskCreateError {
 var number=37;var other=41;let restored=pair(number~,other~)!;
 if number!=42{return 90;}number=9;let answer=drive(give restored);
 if other!=46{return 92;}return answer-46;
}
