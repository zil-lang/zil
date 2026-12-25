import std.int;
fn main()->i32{
 int.parse_u8("0") match {
  .err(_)=>{return 1;},
  .ok(value)=>{
   if value!=0u8 {return 2;}
   let decimal=int.format_u8(value);
   int.parse_u8(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 3;},
    .ok(parsed)=>{if parsed!=value{return 4;}}
   }
  }
 };
 int.parse_u8("255") match {
  .err(_)=>{return 5;},
  .ok(value)=>{
   if value!=255u8 {return 6;}
   let decimal=int.format_u8(value);
   int.parse_u8(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 7;},
    .ok(parsed)=>{if parsed!=value{return 8;}}
   }
  }
 };
 int.parse_u8("-1") match {.err(_)=>{},.ok(_)=>{return 9;}};
 int.parse_u8("256") match {.err(_)=>{},.ok(_)=>{return 10;}};
 int.parse_u8("+") match {.err(_)=>{},.ok(_)=>{return 11;}};
 int.parse_u8("1x") match {.err(_)=>{},.ok(_)=>{return 12;}};
 int.parse_u16("0") match {
  .err(_)=>{return 13;},
  .ok(value)=>{
   if value!=0u16 {return 14;}
   let decimal=int.format_u16(value);
   int.parse_u16(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 15;},
    .ok(parsed)=>{if parsed!=value{return 16;}}
   }
  }
 };
 int.parse_u16("65535") match {
  .err(_)=>{return 17;},
  .ok(value)=>{
   if value!=65535u16 {return 18;}
   let decimal=int.format_u16(value);
   int.parse_u16(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 19;},
    .ok(parsed)=>{if parsed!=value{return 20;}}
   }
  }
 };
 int.parse_u16("-1") match {.err(_)=>{},.ok(_)=>{return 21;}};
 int.parse_u16("65536") match {.err(_)=>{},.ok(_)=>{return 22;}};
 int.parse_u16("+") match {.err(_)=>{},.ok(_)=>{return 23;}};
 int.parse_u16("1x") match {.err(_)=>{},.ok(_)=>{return 24;}};
 int.parse_u32("0") match {
  .err(_)=>{return 25;},
  .ok(value)=>{
   if value!=0u32 {return 26;}
   let decimal=int.format_u32(value);
   int.parse_u32(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 27;},
    .ok(parsed)=>{if parsed!=value{return 28;}}
   }
  }
 };
 int.parse_u32("4294967295") match {
  .err(_)=>{return 29;},
  .ok(value)=>{
   if value!=4294967295u32 {return 30;}
   let decimal=int.format_u32(value);
   int.parse_u32(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 31;},
    .ok(parsed)=>{if parsed!=value{return 32;}}
   }
  }
 };
 int.parse_u32("-1") match {.err(_)=>{},.ok(_)=>{return 33;}};
 int.parse_u32("4294967296") match {.err(_)=>{},.ok(_)=>{return 34;}};
 int.parse_u32("+") match {.err(_)=>{},.ok(_)=>{return 35;}};
 int.parse_u32("1x") match {.err(_)=>{},.ok(_)=>{return 36;}};
 int.parse_u64("0") match {
  .err(_)=>{return 37;},
  .ok(value)=>{
   if value!=0u64 {return 38;}
   let decimal=int.format_u64(value);
   int.parse_u64(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 39;},
    .ok(parsed)=>{if parsed!=value{return 40;}}
   }
  }
 };
 int.parse_u64("18446744073709551615") match {
  .err(_)=>{return 41;},
  .ok(value)=>{
   if value!=18446744073709551615u64 {return 42;}
   let decimal=int.format_u64(value);
   int.parse_u64(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 43;},
    .ok(parsed)=>{if parsed!=value{return 44;}}
   }
  }
 };
 int.parse_u64("-1") match {.err(_)=>{},.ok(_)=>{return 45;}};
 int.parse_u64("18446744073709551616") match {.err(_)=>{},.ok(_)=>{return 46;}};
 int.parse_u64("+") match {.err(_)=>{},.ok(_)=>{return 47;}};
 int.parse_u64("1x") match {.err(_)=>{},.ok(_)=>{return 48;}};
 int.parse_usize("0") match {
  .err(_)=>{return 49;},
  .ok(value)=>{
   if value!=0usize {return 50;}
   let decimal=int.format_usize(value);
   int.parse_usize(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 51;},
    .ok(parsed)=>{if parsed!=value{return 52;}}
   }
  }
 };
 int.parse_usize("18446744073709551615") match {
  .err(_)=>{return 53;},
  .ok(value)=>{
   if value!=18446744073709551615usize {return 54;}
   let decimal=int.format_usize(value);
   int.parse_usize(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 55;},
    .ok(parsed)=>{if parsed!=value{return 56;}}
   }
  }
 };
 int.parse_usize("-1") match {.err(_)=>{},.ok(_)=>{return 57;}};
 int.parse_usize("18446744073709551616") match {.err(_)=>{},.ok(_)=>{return 58;}};
 int.parse_usize("+") match {.err(_)=>{},.ok(_)=>{return 59;}};
 int.parse_usize("1x") match {.err(_)=>{},.ok(_)=>{return 60;}};
 int.parse_i8("-128") match {
  .err(_)=>{return 61;},
  .ok(value)=>{
   if value!=-128i8 {return 62;}
   let decimal=int.format_i8(value);
   int.parse_i8(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 63;},
    .ok(parsed)=>{if parsed!=value{return 64;}}
   }
  }
 };
 int.parse_i8("127") match {
  .err(_)=>{return 65;},
  .ok(value)=>{
   if value!=127i8 {return 66;}
   let decimal=int.format_i8(value);
   int.parse_i8(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 67;},
    .ok(parsed)=>{if parsed!=value{return 68;}}
   }
  }
 };
 int.parse_i8("-129") match {.err(_)=>{},.ok(_)=>{return 69;}};
 int.parse_i8("128") match {.err(_)=>{},.ok(_)=>{return 70;}};
 int.parse_i8("+") match {.err(_)=>{},.ok(_)=>{return 71;}};
 int.parse_i8("1x") match {.err(_)=>{},.ok(_)=>{return 72;}};
 int.parse_i16("-32768") match {
  .err(_)=>{return 73;},
  .ok(value)=>{
   if value!=-32768i16 {return 74;}
   let decimal=int.format_i16(value);
   int.parse_i16(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 75;},
    .ok(parsed)=>{if parsed!=value{return 76;}}
   }
  }
 };
 int.parse_i16("32767") match {
  .err(_)=>{return 77;},
  .ok(value)=>{
   if value!=32767i16 {return 78;}
   let decimal=int.format_i16(value);
   int.parse_i16(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 79;},
    .ok(parsed)=>{if parsed!=value{return 80;}}
   }
  }
 };
 int.parse_i16("-32769") match {.err(_)=>{},.ok(_)=>{return 81;}};
 int.parse_i16("32768") match {.err(_)=>{},.ok(_)=>{return 82;}};
 int.parse_i16("+") match {.err(_)=>{},.ok(_)=>{return 83;}};
 int.parse_i16("1x") match {.err(_)=>{},.ok(_)=>{return 84;}};
 int.parse_i32("-2147483648") match {
  .err(_)=>{return 85;},
  .ok(value)=>{
   if value!=-2147483648i32 {return 86;}
   let decimal=int.format_i32(value);
   int.parse_i32(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 87;},
    .ok(parsed)=>{if parsed!=value{return 88;}}
   }
  }
 };
 int.parse_i32("2147483647") match {
  .err(_)=>{return 89;},
  .ok(value)=>{
   if value!=2147483647i32 {return 90;}
   let decimal=int.format_i32(value);
   int.parse_i32(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 91;},
    .ok(parsed)=>{if parsed!=value{return 92;}}
   }
  }
 };
 int.parse_i32("-2147483649") match {.err(_)=>{},.ok(_)=>{return 93;}};
 int.parse_i32("2147483648") match {.err(_)=>{},.ok(_)=>{return 94;}};
 int.parse_i32("+") match {.err(_)=>{},.ok(_)=>{return 95;}};
 int.parse_i32("1x") match {.err(_)=>{},.ok(_)=>{return 96;}};
 int.parse_i64("-9223372036854775808") match {
  .err(_)=>{return 97;},
  .ok(value)=>{
   if value!=-9223372036854775808i64 {return 98;}
   let decimal=int.format_i64(value);
   int.parse_i64(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 99;},
    .ok(parsed)=>{if parsed!=value{return 100;}}
   }
  }
 };
 int.parse_i64("9223372036854775807") match {
  .err(_)=>{return 101;},
  .ok(value)=>{
   if value!=9223372036854775807i64 {return 102;}
   let decimal=int.format_i64(value);
   int.parse_i64(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 103;},
    .ok(parsed)=>{if parsed!=value{return 104;}}
   }
  }
 };
 int.parse_i64("-9223372036854775809") match {.err(_)=>{},.ok(_)=>{return 105;}};
 int.parse_i64("9223372036854775808") match {.err(_)=>{},.ok(_)=>{return 106;}};
 int.parse_i64("+") match {.err(_)=>{},.ok(_)=>{return 107;}};
 int.parse_i64("1x") match {.err(_)=>{},.ok(_)=>{return 108;}};
 int.parse_isize("-9223372036854775808") match {
  .err(_)=>{return 109;},
  .ok(value)=>{
   if value!=-9223372036854775808isize {return 110;}
   let decimal=int.format_isize(value);
   int.parse_isize(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 111;},
    .ok(parsed)=>{if parsed!=value{return 112;}}
   }
  }
 };
 int.parse_isize("9223372036854775807") match {
  .err(_)=>{return 113;},
  .ok(value)=>{
   if value!=9223372036854775807isize {return 114;}
   let decimal=int.format_isize(value);
   int.parse_isize(decimal.bytes[0..decimal.len]^) match {
    .err(_)=>{return 115;},
    .ok(parsed)=>{if parsed!=value{return 116;}}
   }
  }
 };
 int.parse_isize("-9223372036854775809") match {.err(_)=>{},.ok(_)=>{return 117;}};
 int.parse_isize("9223372036854775808") match {.err(_)=>{},.ok(_)=>{return 118;}};
 int.parse_isize("+") match {.err(_)=>{},.ok(_)=>{return 119;}};
 int.parse_isize("1x") match {.err(_)=>{},.ok(_)=>{return 120;}};
 return 0;
}
