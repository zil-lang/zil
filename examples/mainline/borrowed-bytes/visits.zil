pub fn step<F:Fn^()->i32!bool>(callback:F^)->i32!bool{
    return callback();
}
