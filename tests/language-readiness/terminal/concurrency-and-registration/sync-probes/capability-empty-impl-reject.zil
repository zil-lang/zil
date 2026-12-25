struct Opaque {handle:c_handle,}
impl Send for Opaque {}
impl Share for Opaque {}
fn main(){}
