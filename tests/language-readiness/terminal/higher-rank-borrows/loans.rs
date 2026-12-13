//! Real unused definitions must carry the same alias obligations as instances.
use super::*;

#[test]
fn unused_generic_aliases_are_checked_before_instantiation() {
    let negatives = [
        include_str!("../../mutable-capture-regressions/known-incomplete-unused-generic.zil"),
        "fn bad<T:Copy>(p:T~)->T{let a=p.*~;let b=p.*~;return a.*}fn main(){}",
        "fn bad<T:Copy>(p:T~)->T{let a=p.*^;let b=p.*~;return a.*}fn main(){}",
        "fn bad<T:Copy>(p:T~,flag:bool)->T{let a=p.*^;if flag{let b=p.*~;}return a.*}fn main(){}",
        "fn bad<T:Copy>(p:T)->T{var x=p;let a=x~;let v=x;return a.*}fn main(){}",
        "fn bad<T:Copy>(p:T)->T{var x=[p,p];let a=x[0]~;let v=x[1];return a.*}fn main(){}",
        "fn pair<T:Copy>(a:T~,b:T~){}fn bad<T:Copy>(p:T~){pair(p,p)}fn main(){}",
        "fn bad<T:Copy>(p:T~,flag:bool)->T{let a=p.*^;while flag{let b=p.*~;}return a.*}fn main(){}",
        "fn bad<T:Copy>(x:T)->T^{return x^}fn main(){}",
        "fn relay<T:Copy>(p:T~)->T~{return p}fn bad<T:Copy>(p:T~)->T{let a=relay(p).*~;let b=p.*~;return a.*}fn main(){}",
    ];
    for text in negatives {
        let report = compile_source(&source(text), &CompileOptions::default());
        assert_eq!(
            report.status,
            ResultCategory::SafeReject,
            "{text}: {}",
            report.to_json()
        );
        assert_eq!(
            report.phase,
            zil_base::Phase::Expand,
            "{text}: {}",
            report.to_json()
        );
        assert!(report.artifacts.is_empty(), "{}", report.to_json());
    }
}

#[test]
fn generic_windows_end_at_last_use_and_keep_disjoint_parameters() {
    for text in [
        "fn read<T:Copy>(p:T~)->T{let a=p.*^;let value=a.*;let b=p.*~;return b.*}fn result()->i32{var x=42;return read(x~)}",
        "fn read<T:Copy>(p:T)->T{var x=p;let a=x~;let value=a.*;x=value;return x}fn result()->i32{return read(42)}",
        "fn choose<T:Copy>(p:T~,q:T~)->T{let a=p.*~;let b=q.*~;a.*=b.*;return a.*}fn result()->i32{var x=1;var y=42;return choose(x~,y~)}",
        "fn relay<T:Copy>(p:T~)->T~{let a=p.*~;return a}fn result()->i32{var x=42;return relay(x~).*}",
        "fn read<T:Copy>(p:T~,flag:bool)->T{if flag{let a=p.*~;return a.*}let b=p.*~;return b.*}fn result()->i32{var x=42;return read(x~,false)}",
        "fn read<T:Copy>(p:T~,flag:bool)->T{while flag{let a=p.*~;let value=a.*;}return p.*}fn result()->i32{var x=42;return read(x~,false)}",
        "fn relay<T:Copy>(p:T~)->T~{return p}fn read<T:Copy>(p:T~)->T{let a=relay(p).*~;return a.*}fn result()->i32{var x=42;return read(x~)}",
        "fn relay<T:Copy>(p:[T]~)->[T]~{return p}fn read<T:Copy>(p:[T]~)->T{let a=relay(p)[0]~;return a.*}fn result()->i32{var x=[42];return read(x[..]~)}",
        "fn view<T:StoreElement>(s:Store<T>)->T^{return store_at(s,0)}fn main(){}",
    ] {
        let report = compile_source(&source(text), &CompileOptions::default());
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "{text}: {}",
            report.to_json()
        );
    }
}

#[test]
fn nested_address_headers_cannot_disappear_in_unused_definitions() {
    for text in [
        "fn bad<T:Copy>(p:T^)->T^^{return p^}fn main(){}",
        "fn bad<T:Copy>(p:T^^)->T^^{return p}fn main(){}",
    ] {
        let report = compile_source(&source(text), &CompileOptions::default());
        assert_eq!(
            report.status,
            ResultCategory::Unsupported,
            "{}",
            report.to_json()
        );
        assert_eq!(report.phase, zil_base::Phase::Expand);
    }
}
