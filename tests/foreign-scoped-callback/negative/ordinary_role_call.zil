extern "C" fn register_scope(cb:extern "C" fn(c_handle,i32)->i64,ctx:c_handle)->c_handle;
fn ordinary_close(token:c_handle){}
fn main()->i32{var f=(value:i32)->i32=>value;let body=()->i32=>0;unsafe{let result=c_with_callback(register_scope,ordinary_close,f~,body);return result.1;}}
