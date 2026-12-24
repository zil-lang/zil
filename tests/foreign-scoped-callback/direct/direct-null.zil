extern "C" fn reg(cb:extern "C" fn(c_handle,i32)->i64,ctx:c_handle)->c_handle;
extern "C" fn close(token:c_handle);
extern "C" fn body_called()->i32;
fn main()->i32 {
    var f=(value:i32)->i32=>value+1;
    let body=()->i32=>{trust{return body_called();}};
    trust {
        let result=c_with_callback(reg,close,f~,body);
        if result.0 || result.1 != 0 { return 1; }
    }
    return 0;
}
