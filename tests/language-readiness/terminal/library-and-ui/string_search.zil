import std.string;

fn comparison()->i32!string.Error {
    let text=string.from_utf8("A🙂中\0🙂B",64)!;
    let copy=string.clone(text^,64)!;
    let less=string.from_utf8("A🙂中\0🙂A",64)!;
    let greater=string.from_utf8("A🙂中\0🙂C",64)!;
    if string.compare(text^,copy^)!=0 {return 1;}
    if string.compare(less^,text^)!=-1 {return 2;}
    if string.compare(greater^,text^)!=1 {return 3;}
    return 0;
}

fn searching()->i32!string.Error {
    let text=string.from_utf8("A🙂中\0🙂B",64)!;
    if string.find(text^,"🙂")!!=1 {return 4;}
    if string.find_from(text^,"🙂",2)!!=4 {return 5;}
    if string.find_from(text^,"🙂",5)!!=-1 {return 6;}
    if string.find(text^,"中\0")!!=2 {return 7;}
    if string.find(text^,"")!!=0 {return 8;}
    if string.find_from(text^,"",6)!!=6 {return 9;}
    if string.find(text^,"none")!!=-1 {return 10;}
    return 0;
}

fn failures()->i32!string.Error {
    var text=string.from_utf8("A🙂中\0🙂B",64)!;
    let continuation=[159u8,153u8,130u8];
    string.find(text^,continuation[..]^) match {
        .ok(_)=>{return 11;},
        .err(_)=>{}
    };
    string.find_from(text^,"B",7) match {
        .ok(_)=>{return 12;},
        .err(_)=>{}
    };
    string.find_from(text^,"B",-1) match {
        .ok(_)=>{return 13;},
        .err(_)=>{}
    };
    string.append(text~,"!",0) match {
        .ok(())=>{return 14;},
        .err(_)=>{}
    };
    if string.find_from(text^,"B",5)!!=5 {return 15;}
    return 0;
}

fn collected_positions()->i32!string.Error {
    let text=string.from_utf8("A🙂中\0🙂B",64)!;
    var hits:Vec<i64>=Vec.new();
    if !hits.reserve(2) {return 16;}
    hits.push(string.find(text^,"🙂")!);
    hits.push(string.find_from(text^,"🙂",2)!);
    if hits.len()!=2 || hits.at(0).*!=1 || hits.at(1).*!=4 {return 17;}
    return 0;
}

fn main()->i32!string.Error {
    let first=comparison()!;
    if first!=0 {return first;}
    let second=searching()!;
    if second!=0 {return second;}
    let third=failures()!;
    if third!=0 {return third;}
    return collected_positions();
}
