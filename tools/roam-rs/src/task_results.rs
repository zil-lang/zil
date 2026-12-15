//! Independent oracle for a Task retaining two input ports and returning one.
use crate::search;
use serde_json::{Value, json};

pub const CONTRACT: &str = "zil-task-result-native/1";
pub const PROPERTY: &str = "task.retained-result-and-cleanup";
pub const MAX_PROGRAMS: usize = 32;
pub const RULE_REFERENCE: &str = "spec/semantic-scopes.md#跨阶段语义不变量与按操作组合的判定规则";
pub const SHAPES: [&str; 4] = ["compact", "compact-relay", "complete", "complete-relay"];
pub const EXITS: [&str; 4] = [
    "ready",
    "cancel-before-start",
    "cancel-after-pending",
    "allocation-error",
];
pub const PREMISES: [&str; 2] = ["worker-result-source", "active-input-write"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    Ready,
    CancelBeforeStart,
    CancelAfterPending,
    AllocationError,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Premise {
    Complete,
    WorkerResultSource,
    ActiveInputWrite,
}

struct Program {
    complete_context: bool,
    relay: bool,
    exit: Exit,
    premise: Premise,
}

impl Program {
    fn parse(value: &Value) -> Result<Self, String> {
        if value.as_object().is_none_or(|fields| fields.len() != 3) {
            return Err("Task program needs exactly shape, exit and premise".into());
        }
        let (complete_context, relay) = match value["shape"].as_str() {
            Some("compact") => (false, false),
            Some("compact-relay") => (false, true),
            Some("complete") => (true, false),
            Some("complete-relay") => (true, true),
            _ => return Err("unknown Task context or relay path".into()),
        };
        let exit = match value["exit"].as_str() {
            Some("ready") => Exit::Ready,
            Some("cancel-before-start") => Exit::CancelBeforeStart,
            Some("cancel-after-pending") => Exit::CancelAfterPending,
            Some("allocation-error") => Exit::AllocationError,
            _ => return Err("unknown Task exit".into()),
        };
        let premise = match value["premise"].as_str() {
            Some("complete") => Premise::Complete,
            Some("worker-result-source") if exit == Exit::Ready => Premise::WorkerResultSource,
            Some("active-input-write") if exit == Exit::Ready => Premise::ActiveInputWrite,
            _ => return Err("unknown Task premise mutation or non-Ready control".into()),
        };
        Ok(Self {
            complete_context,
            relay,
            exit,
            premise,
        })
    }
}

pub fn validate(program: &Value) -> Result<(), String> {
    Program::parse(program).map(|_| ())
}

pub fn contract(program: &Value) -> Result<Value, String> {
    let p = Program::parse(program)?;
    if p.premise != Premise::Complete {
        return Ok(json!({"observation":{"kind":"safe-reject","premise":program["premise"]}}));
    }
    let (stdout, exit, polls, selected) = match p.exit {
        Exit::Ready => (
            "AB",
            42,
            &["Pending", "Ready", "Closed"][..],
            Some("pointer"),
        ),
        Exit::CancelBeforeStart => ("", 17, &["Cancelled", "Closed"][..], None),
        Exit::CancelAfterPending => ("A", 23, &["Pending", "Closed"][..], None),
        Exit::AllocationError => ("", 29, &[][..], None),
    };
    let allocated = p.exit != Exit::AllocationError;
    let stderr = if allocated {
        "frame:allocated\nframe:freed\n"
    } else {
        "frame:allocation-failed\n"
    };
    Ok(json!({
        "publicContextInputCoordinates": if p.complete_context { [1, 2] } else { [0, 1] },
        "workerInputCoordinates": [1, 2],
        "ownerRelays": u8::from(p.relay),
        "polls": polls,
        "selectedResultAfterDestroy": selected,
        "allocationAttempts": 1,
        "releasedFrames": u8::from(allocated),
        "observation": {"kind":"lifecycle","stdout":stdout,"stderr":stderr,"exit":exit},
    }))
}

pub fn expected(program: &Value) -> Result<Value, String> {
    Ok(contract(program)?["observation"].take())
}

pub fn property(program: &Value) -> &'static str {
    match program["premise"].as_str() {
        Some("worker-result-source") => "task.worker-result-source",
        Some("active-input-write") => "task.active-input-write",
        _ => PROPERTY,
    }
}

fn released_inputs(scratch: i32, number: i32, fault: i32) -> String {
    format!(
        r#"
       scratch_parent.*={scratch}
       q.*={number}
       let released=scratch_parent.*
       let changed=q.*
       let restored=p.*
       return released+changed+restored-{scratch}-{number}+{fault}
    "#
    )
}

pub fn source(program: &Value, fault: bool) -> Result<String, String> {
    let p = Program::parse(program)?;
    let relay = if p.relay {
        "fn relay<@s,@b>(t:Task<@s,i32^b>)->Task<@s,i32^b>{return t}"
    } else {
        ""
    };
    let wrap_task = |expr: &str| {
        if p.relay {
            format!("relay({expr})")
        } else {
            expr.to_string()
        }
    };
    let result = if p.premise == Premise::WorkerResultSource {
        "scratch"
    } else {
        "pointer"
    };
    let write = if p.premise == Premise::ActiveInputWrite {
        "scratch_parent.*=99"
    } else {
        ""
    };
    let cap: i64 = if p.exit == Exit::AllocationError { 0 } else { 1 };
    let fault = i32::from(fault && p.premise == Premise::Complete);
    let prefix_arg = if p.complete_context { "7," } else { "" };
    let prefix_param = if p.complete_context { "prefix:i32," } else { "" };
    let prefix_use = if p.complete_context { "let local=prefix;" } else { "" };

    let worker_body = match p.exit {
        Exit::Ready | Exit::AllocationError => format!(
            r#"
    {prefix_use}
    unsafe{{roam_task_emit(65)}}
    yield_now()
    let observed=scratch.*
    unsafe{{roam_task_emit(66)}}
    return {result}
"#
        ),
        Exit::CancelBeforeStart => format!(
            r#"
    {prefix_use}
    let _p=pin.get()
    unsafe{{roam_task_emit(65)}}
    yield_now()
    unsafe{{roam_task_emit(66)}}
    return {result}
"#
        ),
        Exit::CancelAfterPending => format!(
            r#"
    {prefix_use}
    unsafe{{roam_task_emit(65)}}
    entered.fire()
    hold.wait()
    unsafe{{roam_task_emit(66)}}
    return {result}
"#
        ),
    };

    let worker_sig = match p.exit {
        Exit::CancelBeforeStart => format!(
            "fn worker<@a,@b,@c>({prefix_param}scratch:i32^a,pointer:i32^b,pin:Cell<i32>^c)->i32^b"
        ),
        Exit::CancelAfterPending => format!(
            "fn worker<@a,@b,@c,@d>({prefix_param}scratch:i32^a,pointer:i32^b,entered:task.Signal^c,hold:task.Signal^d)->i32^b"
        ),
        Exit::Ready | Exit::AllocationError => {
            format!("fn worker<@a,@b>({prefix_param}scratch:i32^a,pointer:i32^b)->i32^b")
        }
    };

    let start_call = match p.exit {
        Exit::CancelBeforeStart => format!("worker({prefix_arg}scratch_parent^,q^,pin^)"),
        Exit::CancelAfterPending => format!("worker({prefix_arg}scratch_parent^,q^,entered^,hold^)"),
        Exit::Ready | Exit::AllocationError => format!("worker({prefix_arg}scratch_parent^,q^)"),
    };

    let task_expr = wrap_task(&format!("res.start@s(() => {start_call})"));
    let failed = released_inputs(31, 29, fault);

    let main_body = match p.exit {
        Exit::Ready | Exit::AllocationError => format!(
            r#"
    let grp=task.Group.new({cap}i64)
    var got_ok=false
    var observed=0
    s:{{
        match grp.try_reserve(() => {start_call}){{
            Option.Some(res)=>{{
                unsafe{{roam_task_mark(1)}}
                let owner={task_expr}
                {write}
                let ptr_res=owner.wait()
                observed=ptr_res.*
                got_ok=true
            }},
            Option.None()=>{{
                unsafe{{roam_task_mark(3)}}
            }}
        }}
    }}
    if got_ok {{
        unsafe{{roam_task_mark(2)}}
        if grp.available() != 1i64 {{ return 94 }}
        scratch_parent.*=10
        let released=scratch_parent.*
        q.*=43
        let changed=q.*
        let restored=p.*
        return observed+released+changed+restored-96+{fault}
    }}
    {failed}
"#
        ),
        Exit::CancelBeforeStart => {
            let released = released_inputs(13, 17, fault);
            format!(
                r#"
    let grp=task.Group.new(1i64)
    let pin=Cell.new(0)
    s:{{
        match grp.try_reserve(() => {start_call}){{
            Option.Some(res)=>{{
                unsafe{{roam_task_mark(1)}}
                let owner={task_expr}
                let _=owner.cancel()
            }},
            Option.None()=>{{ return 92 }}
        }}
    }}
    unsafe{{roam_task_mark(2)}}
    if grp.available() != 1i64 {{ return 94 }}
    {released}
"#
            )
        }
        Exit::CancelAfterPending => {
            let released = released_inputs(13, 23, fault);
            format!(
                r#"
    let grp=task.Group.new(1i64)
    let entered=task.Signal.new()
    let hold=task.Signal.new()
    s:{{
        match grp.try_reserve(() => {start_call}){{
            Option.Some(res)=>{{
                unsafe{{roam_task_mark(1)}}
                let owner={task_expr}
                entered.wait()
                let _=owner.cancel()
            }},
            Option.None()=>{{ return 92 }}
        }}
    }}
    unsafe{{roam_task_mark(2)}}
    if grp.available() != 1i64 {{ return 94 }}
    {released}
"#
            )
        }
    };

    Ok(format!(
        r#"
import std.task;
extern "C" fn roam_task_emit(byte:i32);
extern "C" fn roam_task_mark(kind:i32);
{worker_sig}{{{worker_body}}}
{relay}
fn main()->i32{{
    var scratch=9
    let scratch_parent=scratch~
    var number=42
    let p=number~
    let q=p.*~
    {main_body}
}}
"#
    ))
}

fn program(shape: &str, exit: &str, premise: &str) -> Value {
    json!({"shape":shape,"exit":exit,"premise":premise})
}

fn trace(programs: impl IntoIterator<Item = Value>) -> Value {
    json!({"format":"roam/1","contract":CONTRACT,"steps":programs.into_iter()
        .map(|program|json!({"op":"run","program":program})).collect::<Vec<_>>()})
}

pub fn fixed() -> Vec<(String, Value)> {
    let mut cases = Vec::new();
    for shape in SHAPES {
        for exit in EXITS {
            cases.push((
                format!("{shape}-{exit}"),
                trace([program(shape, exit, "complete")]),
            ));
        }
        for premise in PREMISES {
            cases.push((
                format!("{shape}-reject-{premise}"),
                trace([program(shape, EXITS[0], premise)]),
            ));
        }
    }
    cases
}

pub fn generate(seed: i64, steps: usize) -> Value {
    let mut random = seed as u32;
    let cases = fixed();
    let programs = (0..steps.min(MAX_PROGRAMS)).map(|_| {
        let index =
            ((u64::from(search::random_next(&mut random)) * cases.len() as u64) >> 32) as usize;
        cases[index].1["steps"][0]["program"].clone()
    });
    let mut result = trace(programs);
    result["seed"] = json!(seed);
    result
}

pub fn candidates(case: &Value) -> Vec<Value> {
    let Some(steps) = case["steps"].as_array() else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let Ok(program) = Program::parse(&step["program"]) else {
            continue;
        };
        let reductions: &[&str] = match (program.complete_context, program.relay) {
            (false, false) => &[],
            (false, true) | (true, false) => &["compact"],
            (true, true) => &["complete", "compact-relay"],
        };
        for shape in reductions {
            let mut reduced = case.clone();
            reduced["steps"][index]["program"]["shape"] = json!(shape);
            candidates.push(reduced);
        }
    }
    candidates
}

pub fn observed(expected: &Value, observation: Value, compile: &Value) -> Value {
    if expected["kind"] != "safe-reject" || compile["status"] != "SafeReject" {
        return observation;
    }
    let diagnostic = &compile["diagnostics"][0];
    let reason = (
        compile["phase"].as_str().unwrap_or(""),
        diagnostic["code"].as_str().unwrap_or(""),
        diagnostic["message"].as_str().unwrap_or(""),
    );
    let matches = match expected["premise"].as_str() {
        Some("worker-result-source") => {
            reason
                == (
                    "types",
                    "E-SEMANTIC-ORIGINAL",
                    "original address changes a rigid lifetime anchor",
                )
                || (reason.0 == "types" && reason.1 == "E-TYPE-MISMATCH")
                || (reason.0 == "analyze"
                    && reason.1 == "E-SAFETY-SOLVE"
                    && reason.2.contains("RegionEscape"))
        }
        Some("active-input-write") => {
            reason
                == (
                    "analyze",
                    "E-BORROW-CONFLICT",
                    "simultaneously live access overlaps an actual stored target/parent loan",
                )
                || (reason.0 == "analyze"
                    && reason.1 == "E-SAFETY-SOLVE"
                    && reason.2.contains("LoanConflict"))
        }
        _ => false,
    };
    if matches {
        expected.clone()
    } else {
        observation
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_cases_cover_each_shape_exit_and_nearest_rejection() {
        let cases = fixed();
        assert_eq!(cases.len(), SHAPES.len() * (EXITS.len() + PREMISES.len()));
        for (shape, cases) in SHAPES.into_iter().zip(cases.chunks_exact(6)) {
            for (exit, (_, case)) in EXITS.into_iter().zip(cases) {
                let p = &case["steps"][0]["program"];
                assert_eq!(p, &program(shape, exit, "complete"));
                assert_eq!(expected(p).unwrap()["kind"], "lifecycle");
            }
            for (premise, (_, case)) in PREMISES.into_iter().zip(&cases[4..]) {
                let p = &case["steps"][0]["program"];
                assert_eq!(p, &program(shape, "ready", premise));
                assert_eq!(expected(p).unwrap()["kind"], "safe-reject");
            }
        }
        assert_eq!(generate(51, MAX_PROGRAMS + 1), generate(51, MAX_PROGRAMS));
    }

    #[test]
    fn shrinking_preserves_exit_and_the_single_changed_premise() {
        let original = trace([program("complete-relay", "ready", PREMISES[1])]);
        let candidates = candidates(&original);
        assert_eq!(candidates.len(), 2);
        for candidate in candidates {
            let shrunk = &candidate["steps"][0]["program"];
            assert_eq!(shrunk["exit"], "ready");
            assert_eq!(shrunk["premise"], PREMISES[1]);
            validate(shrunk).unwrap();
        }
        assert!(validate(&program("complete", "allocation-error", PREMISES[1])).is_err());
    }

    #[test]
    fn a_later_or_unrelated_diagnostic_does_not_establish_a_rejection() {
        let expected = expected(&program("compact-relay", "ready", PREMISES[0])).unwrap();
        let failure = json!({"kind":"compile-failure"});
        let intended = json!({"code":"E-SEMANTIC-ORIGINAL", "message":"original address changes a rigid lifetime anchor"});
        let unrelated = json!({"code":"E-SEMANTIC-ORIGINAL", "message":"other declaration"});
        let compile = |status, diagnostics| json!({"phase":"types","status":status,"diagnostics":diagnostics});
        for (status, diagnostics, want) in [
            ("SafeReject", json!([intended.clone()]), &expected),
            ("SafeReject", json!([unrelated, intended.clone()]), &failure),
            ("Unsupported", json!([intended]), &failure),
        ] {
            assert_eq!(
                &observed(&expected, failure.clone(), &compile(status, diagnostics)),
                want
            );
        }
    }
}
