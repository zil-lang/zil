extern "C" fn register_scope(cb:extern "C" fn(c_handle,i32)->i64,ctx:c_handle)->c_handle;
extern "C" fn close_scope(token:c_handle);
fn main()->i32{var count=0;var f=(value:i32)->i32=>{count+=value;return count;};let body=()->i32=>0;unsafe{let result=c_with_callback(register_scope,close_scope,f~,body);return result.1;}}
