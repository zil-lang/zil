fn worker(seed:i32)->i32 {
    task_yield()
    task_yield()
    return seed+1
}
fn main()->i32 {
    var before=task_start(worker,7)
    if !task_valid(before) {return 10}
    task_request_cancel(before~)
    task_request_cancel(before~)
    let (s0,v0)=task_poll(before~)
    if s0!=3 || v0!=0 {return 11}
    if !task_poll_close(before~) {return 12}
    task_finish_destroy(give before)
    var mid=task_start(worker,7)
    if !task_valid(mid) {return 13}
    let (s1,v1)=task_poll(mid~)
    if s1!=0 || v1!=0 {return 14}
    task_request_cancel(mid~)
    let (s2,v2)=task_poll(mid~)
    if s2!=3 || v2!=0 {return 15}
    if !task_poll_close(mid~) {return 16}
    task_finish_destroy(give mid)
    var late=task_start(worker,7)
    if !task_valid(late) {return 21}
    task_poll(late~)
    let (sl,vl)=task_poll(late~)
    if sl!=0 || vl!=0 {return 22}
    task_request_cancel(late~)
    let (sc,vc)=task_poll(late~)
    if sc!=3 || vc!=0 {return 23}
    if !task_poll_close(late~) {return 24}
    task_finish_destroy(give late)
    var after=task_start(worker,7)
    if !task_valid(after) {return 17}
    task_poll(after~)
    task_poll(after~)
    let (s3,v3)=task_poll(after~)
    if s3!=1 || v3!=8 {return 18}
    task_request_cancel(after~)
    let (s4,v4)=task_poll(after~)
    if s4!=2 || v4!=0 {return 19}
    if !task_poll_close(after~) {return 20}
    task_finish_destroy(give after)
    return 0
}
