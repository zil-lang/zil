extern "C" fn close_scope(token:c_handle);
fn ordinary(cb:extern "C" fn(c_handle,i32)->i64,ctx:c_handle)->c_handle{return ctx;}
fn main()->i32{var f=(value:i32)->i32=>value;let body=()->i32=>0;unsafe{let result=c_with_callback(ordinary,close_scope,f~,body);return result.1;}}
