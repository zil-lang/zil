pub fn ready<@a>(pointer:i32^a)->Poll<i32^a>!TaskPollState{return Poll::<i32^a>.Ready(pointer)}
pub fn pending<@a>(pointer:i32^a)->Poll<i32^a>!TaskPollState{return Poll::<i32^a>.Pending()}
pub fn failed<@a>(pointer:i32^a)->Poll<i32^a>!TaskPollState{return TaskPollState.Invalid()}
pub fn relay<@a>(value:Poll<i32^a>!TaskPollState)->Poll<i32^a>!TaskPollState{return value}
pub fn read<@a>(value:Poll<i32^a>!TaskPollState)->i32!TaskPollState{
 let local=relay(value)!
 match local{
  Poll.Pending()=>{return 3},
  Poll.Ready(pointer)=>{return pointer.*}
 }
}
