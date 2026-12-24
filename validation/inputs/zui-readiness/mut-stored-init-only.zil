struct View<@a>{p:i64~a,}fn make<@a>(p:i64~a)->View<@a>{return View::<@a>{p:p};}fn main(){var n:i64=40;let v=make(n~);}
