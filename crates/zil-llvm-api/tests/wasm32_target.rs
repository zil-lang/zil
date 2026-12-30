#![cfg(feature = "native")]

use std::sync::{Arc, Barrier};
use zil_llvm_api::model::{
    Arg, Block, Function, Inst, Item, Linkage, Module, Op, Param, Signature, Ty, Val,
};
use zil_llvm_api::{Config, ErrorKind, Optimization};

fn simple_add_module(triple: &str) -> Module {
    Module {
        triple: triple.into(),
        fingerprint: "wasm32-smoke".into(),
        items: vec![Item::Function(Function {
            name: "zil_entry".into(),
            linkage: Linkage::External,
            signature: Signature::new(
                Ty::Int(32),
                vec![Param::new(Ty::Int(32), "a"), Param::new(Ty::Int(32), "b")],
            ),
            attrs: Vec::new(),
            blocks: Some(vec![Block {
                name: "entry".into(),
                instructions: vec![
                    Inst::new(
                        Some("sum".into()),
                        Op::Binary {
                            opcode: "add".into(),
                            ty: Ty::Int(32),
                            left: Val::Local("a".into()),
                            right: Val::Local("b".into()),
                        },
                    ),
                    Inst::new(
                        None,
                        Op::Return(Some(Arg::new(Ty::Int(32), Val::Local("sum".into())))),
                    ),
                ],
            }]),
        })],
    }
}

#[test]
fn wasm32_structured_emission_and_concurrent_registry_init() {
    let wasm_mod = Arc::new(simple_add_module("wasm32-unknown-unknown"));
    let x64_mod = Arc::new(simple_add_module("x86_64-unknown-linux-gnu"));
    let barrier = Arc::new(Barrier::new(4));

    let mut handles = Vec::new();
    for tid in 0..4 {
        let b = Arc::clone(&barrier);
        let wm = Arc::clone(&wasm_mod);
        let xm = Arc::clone(&x64_mod);
        handles.push(std::thread::spawn(move || {
            b.wait();
            if tid % 2 == 0 {
                let opt = if tid == 0 {
                    Optimization::O0
                } else {
                    Optimization::O2
                };
                let res = zil_llvm_api::compile_module(&wm, &Config::wasm32_mvp(opt), &|| false);
                (true, opt, res)
            } else {
                let opt = if tid == 1 {
                    Optimization::O0
                } else {
                    Optimization::O2
                };
                let res = zil_llvm_api::compile_module(
                    &xm,
                    &Config::x86_64("x86_64-unknown-linux-gnu", opt),
                    &|| false,
                );
                (false, opt, res)
            }
        }));
    }

    for h in handles {
        let (is_wasm, _opt, res) = h.join().expect("worker thread must not panic");
        if is_wasm {
            match res {
                Ok(obj) => {
                    assert!(
                        obj.bytes.starts_with(b"\0asm"),
                        "wasm32 object must start with \\0asm magic"
                    );
                    assert_eq!(obj.receipt.triple, "wasm32-unknown-unknown");
                    assert_eq!(obj.receipt.cpu, "mvp");
                    assert_eq!(
                        obj.receipt.features,
                        "+mutable-globals,+sign-ext,+nontrapping-fptoint,+bulk-memory"
                    );
                    assert_eq!(obj.receipt.relocation, "Static");
                    assert_eq!(obj.receipt.input_kind, "builder");
                    assert_eq!(obj.receipt.parse_ns, 0);
                    assert!(
                        obj.receipt.data_layout.contains("p:32:32"),
                        "unexpected wasm32 data_layout: {}",
                        obj.receipt.data_layout
                    );
                }
                Err(err) => {
                    // On an X86-only DSO without WebAssembly component, must cleanly return Unsupported.
                    assert_eq!(
                        err.kind,
                        ErrorKind::Unsupported,
                        "unexpected error when WebAssembly component absent: {err:?}"
                    );
                }
            }
        } else {
            let obj = res.expect("x86_64 emission must always succeed");
            assert!(obj.bytes.starts_with(b"\x7fELF"));
            assert_eq!(obj.receipt.cpu, "x86-64");
            assert_eq!(obj.receipt.relocation, "PIC");
        }
    }
}
