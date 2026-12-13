pub struct Value{pub number:i32}
pub fn worker<@worker_bound>(pointer:Value^worker_bound)->Value^worker_bound{
 return pointer
}
