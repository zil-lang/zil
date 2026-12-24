import std.syntax as syntax;
import common.model as model;
import generators as gen;
#emit gen.getter(model.Hidden,syntax.export("get_secret"));
fn main()->i32 { return 0; }
