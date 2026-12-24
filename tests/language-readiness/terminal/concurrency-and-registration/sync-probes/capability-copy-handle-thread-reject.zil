struct Opaque {handle:c_handle,}
fn worker(value:Opaque)->i32 {if value.handle==c_null() {return 0;}return 1;}
fn main()->i32 {
    let op = Opaque{handle:c_null()};
    return blocking(() => worker(op));
}
