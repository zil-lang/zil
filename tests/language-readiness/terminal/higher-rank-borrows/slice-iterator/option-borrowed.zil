fn next<@s>(slice:[i64]^s)->Option<i64^s>{return Option::<i64^s>.Some(slice[0]^);}
fn result()->i64{let values:[i64;1]=[42];let item=next(values[..]^);item match {Option.Some(value)=>{return value.*;},Option.None()=>{return 0;}};}
