pub enum Poll<T> { Pending(), Ready(T), }
pub enum PollErr { Invalid(), }
pub fn ready<@a>(pointer:i32^a)->Poll<i32^a>!PollErr{return Poll::<i32^a>.Ready(pointer);}
pub fn pending<@a>(pointer:i32^a)->Poll<i32^a>!PollErr{return Poll::<i32^a>.Pending();}
pub fn failed<@a>(pointer:i32^a)->Poll<i32^a>!PollErr{return .err(PollErr.Invalid());}
pub fn relay<@a>(value:Poll<i32^a>!PollErr)->Poll<i32^a>!PollErr{return value;}
pub fn read<@a>(value:Poll<i32^a>!PollErr)->i32!PollErr{
 let local=relay(value)!;
 local match {
  Poll.Pending()=>{return 3;},
  Poll.Ready(pointer)=>{return pointer.*;}
 };
}
