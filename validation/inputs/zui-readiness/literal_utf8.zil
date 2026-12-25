import std.string;
fn main()->i32!string.Error {let label=string.from_utf8("按钮",64)!;return i32(string.byte_len(label^));}
