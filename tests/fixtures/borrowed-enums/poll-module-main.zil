import api
fn bridge<@a>(value:Poll<i32^a>!TaskPollState)->Poll<i32^a>!TaskPollState{return api.relay(value)}
fn main()->i32!TaskPollState{
 let number=39
 var spare=1
 let failed=api.failed(spare^)
 spare=9
 let pending=api.pending(spare^)
 spare=11
 let local=bridge(api.ready(number^))
 return api.read(local)!+api.read(pending)!+spare-53
}
