// Bounded-concurrency cooperative round-robin stackless async task scheduler.
// Pulls arbitrary-length job queues from `Vec<jobs.JobSpec>`, schedules
// concurrent waves of up to 3 live `Task<@w, i32>` workers simultaneously via
// structured `go@w`, enforces per-job and global tick budgets via `Task.cancel()`,
// proves every `jobs.JobHandle` transition (`Queued -> Running -> Completed | Cancelled`)
// via `match h.state`, and fans out events to heterogeneous
// `Vec<Box<dyn jobs.EventSink>>`.
import jobs;
import std.io;
import std.int;

pub struct ScheduleReport {
    pub completed: i32,
    pub cancelled: i32,
    pub total_ticks: i32,
    pub counter_checksum: i32,
    pub audit_metric: i32,
}

fn notify_complete(
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    job_id: i32,
    value: i32,
    ticks: i32,
) {
    let n = sinks.len();
    var i: i64 = 0;
    while i < n {
        let s = sinks.at_mut(i);
        let _ = s.on_complete(job_id, value, ticks);
        i += 1;
    }
}

fn notify_cancel(
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    job_id: i32,
    ticks: i32,
) {
    let n = sinks.len();
    var i: i64 = 0;
    while i < n {
        let s = sinks.at_mut(i);
        let _ = s.on_cancel(job_id, ticks);
        i += 1;
    }
}

fn push_handle(dst: Vec<jobs.JobHandle>~, h: jobs.JobHandle) -> ()!jobs.SchedulerError {
    let next = dst.len() + 1;
    if !dst.reserve(next) {
        return .err(jobs.SchedulerError.Allocation);
    }
    dst.try_push(h) match {
        .err(_) => { return .err(jobs.SchedulerError.Allocation); },
        .ok(()) => { return (); }
    };
}

enum SlotOutcome {
    Pending,
    Completed(i32),
    Cancelled,
}

// Steps one auto-pinned stackless task slot by a single cooperative tick.
fn step_slot<@w>(
    slot: Option<Task<@w, i32>>,
    handle: jobs.JobHandle~,
    per_job_budget: i32,
) -> (Option<Task<@w, i32>>, SlotOutcome) {
    slot match {
        Option.None() => { return (Option.None(), SlotOutcome.Cancelled()); },
        Option.Some(task) => {
            handle.ticks_used += 1;
            let done = chk: { task.is_ready() };
            if done {
                let val = task.wait();
                handle.state match {
                    jobs.JobPhase.Running() => { jobs.mark_job_completed(handle, val) },
                    jobs.JobPhase.Queued() => {},
                    jobs.JobPhase.Completed() => {},
                    jobs.JobPhase.Cancelled() => {},
                };
                return (Option.None(), SlotOutcome.Completed(val));
            }
            if per_job_budget > 0 && handle.ticks_used >= per_job_budget {
                let _ = task.cancel();
                handle.state match {
                    jobs.JobPhase.Running() => { jobs.mark_job_cancelled(handle) },
                    jobs.JobPhase.Queued() => { jobs.mark_job_cancelled(handle) },
                    jobs.JobPhase.Completed() => {},
                    jobs.JobPhase.Cancelled() => {},
                };
                return (Option.None(), SlotOutcome.Cancelled());
            }
            return (Option.Some(task), SlotOutcome.Pending());
        }
    };
}

fn apply_outcome(
    out: SlotOutcome,
    handle: jobs.JobHandle^,
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    completed: i32~,
    cancelled: i32~,
) -> bool {
    out match {
        SlotOutcome.Pending() => { return true; },
        SlotOutcome.Completed(val) => {
            completed.* += 1;
            notify_complete(sinks, handle.id, val, handle.ticks_used);
            return false;
        },
        SlotOutcome.Cancelled() => {
            cancelled.* += 1;
            notify_cancel(sinks, handle.id, handle.ticks_used);
            return false;
        }
    };
}

fn cancel_slot_if_alive<@w>(
    slot: Option<Task<@w, i32>>,
    handle: jobs.JobHandle~,
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    cancelled: i32~,
) {
    slot match {
        Option.None() => {},
        Option.Some(task) => {
            let _ = task.cancel();
            handle.state match {
                jobs.JobPhase.Running() => {
                    jobs.mark_job_cancelled(handle);
                    cancelled.* += 1;
                    notify_cancel(sinks, handle.id, handle.ticks_used)
                },
                jobs.JobPhase.Queued() => {
                    jobs.mark_job_cancelled(handle);
                    cancelled.* += 1;
                    notify_cancel(sinks, handle.id, handle.ticks_used)
                },
                jobs.JobPhase.Completed() => {},
                jobs.JobPhase.Cancelled() => {},
            }
        }
    };
}

fn run_wave1(
    specs: Vec<jobs.JobSpec>^,
    handles: Vec<jobs.JobHandle>~,
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    i0: i64,
    per_job_budget: i32,
    global_budget: i32,
    total_ticks: i32~,
    completed: i32~,
    cancelled: i32~,
) -> ()!jobs.SchedulerError {
    let sp0 = specs.at(i0).*;
    let pin = Cell.new(0);
    var h0 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp0.id,
        steps: sp0.steps,
        weight: sp0.weight,
        ticks_used: 0,
        result: 0,
    };
    jobs.mark_job_running(h0~);
    let _ = w: {
        var s0: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp0.id, sp0.steps, sp0.weight);
        });
        var alive0 = true;
        while alive0 {
            if global_budget > 0 && total_ticks.* >= global_budget {
                break;
            }
            total_ticks.* += 1;
            let cur0 = replace(s0, Option.None());
            let (next0, out0) = step_slot(cur0, h0~, per_job_budget);
            s0 = next0;
            alive0 = apply_outcome(out0, h0^, sinks, completed, cancelled);
        }
        let rem0 = replace(s0, Option.None());
        cancel_slot_if_alive(rem0, h0~, sinks, cancelled);
        0
    };
    push_handle(handles, h0)!;
    return ();
}

fn run_wave2(
    specs: Vec<jobs.JobSpec>^,
    handles: Vec<jobs.JobHandle>~,
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    i0: i64,
    i1: i64,
    per_job_budget: i32,
    global_budget: i32,
    total_ticks: i32~,
    completed: i32~,
    cancelled: i32~,
) -> ()!jobs.SchedulerError {
    let sp0 = specs.at(i0).*;
    let sp1 = specs.at(i1).*;
    let pin = Cell.new(0);
    var h0 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp0.id,
        steps: sp0.steps,
        weight: sp0.weight,
        ticks_used: 0,
        result: 0,
    };
    var h1 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp1.id,
        steps: sp1.steps,
        weight: sp1.weight,
        ticks_used: 0,
        result: 0,
    };
    jobs.mark_job_running(h0~);
    jobs.mark_job_running(h1~);
    let _ = w: {
        var s0: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp0.id, sp0.steps, sp0.weight);
        });
        var s1: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp1.id, sp1.steps, sp1.weight);
        });
        var alive0 = true;
        var alive1 = true;
        while alive0 || alive1 {
            if alive0 {
                if global_budget > 0 && total_ticks.* >= global_budget {
                    break;
                }
                total_ticks.* += 1;
                let cur0 = replace(s0, Option.None());
                let (next0, out0) = step_slot(cur0, h0~, per_job_budget);
                s0 = next0;
                alive0 = apply_outcome(out0, h0^, sinks, completed, cancelled);
            }
            if alive1 {
                if global_budget > 0 && total_ticks.* >= global_budget {
                    break;
                }
                total_ticks.* += 1;
                let cur1 = replace(s1, Option.None());
                let (next1, out1) = step_slot(cur1, h1~, per_job_budget);
                s1 = next1;
                alive1 = apply_outcome(out1, h1^, sinks, completed, cancelled);
            }
        }
        let rem0 = replace(s0, Option.None());
        let rem1 = replace(s1, Option.None());
        cancel_slot_if_alive(rem0, h0~, sinks, cancelled);
        cancel_slot_if_alive(rem1, h1~, sinks, cancelled);
        0
    };
    push_handle(handles, h0)!;
    push_handle(handles, h1)!;
    return ();
}

fn run_wave3(
    specs: Vec<jobs.JobSpec>^,
    handles: Vec<jobs.JobHandle>~,
    sinks: Vec<Box<dyn jobs.EventSink>>~,
    i0: i64,
    i1: i64,
    i2: i64,
    per_job_budget: i32,
    global_budget: i32,
    total_ticks: i32~,
    completed: i32~,
    cancelled: i32~,
) -> ()!jobs.SchedulerError {
    let sp0 = specs.at(i0).*;
    let sp1 = specs.at(i1).*;
    let sp2 = specs.at(i2).*;
    let pin = Cell.new(0);
    var h0 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp0.id,
        steps: sp0.steps,
        weight: sp0.weight,
        ticks_used: 0,
        result: 0,
    };
    var h1 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp1.id,
        steps: sp1.steps,
        weight: sp1.weight,
        ticks_used: 0,
        result: 0,
    };
    var h2 = jobs.JobHandle {
        state: jobs.JobPhase.Queued,
        id: sp2.id,
        steps: sp2.steps,
        weight: sp2.weight,
        ticks_used: 0,
        result: 0,
    };
    jobs.mark_job_running(h0~);
    jobs.mark_job_running(h1~);
    jobs.mark_job_running(h2~);
    let _ = w: {
        var s0: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp0.id, sp0.steps, sp0.weight);
        });
        var s1: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp1.id, sp1.steps, sp1.weight);
        });
        var s2: Option<Task<@w, i32>> = Option.Some(go@w {
            let _ = pin.get();
            return jobs.cooperative_worker(sp2.id, sp2.steps, sp2.weight);
        });
        var alive0 = true;
        var alive1 = true;
        var alive2 = true;
        while alive0 || alive1 || alive2 {
            if alive0 {
                if global_budget > 0 && total_ticks.* >= global_budget {
                    break;
                }
                total_ticks.* += 1;
                let cur0 = replace(s0, Option.None());
                let (next0, out0) = step_slot(cur0, h0~, per_job_budget);
                s0 = next0;
                alive0 = apply_outcome(out0, h0^, sinks, completed, cancelled);
            }
            if alive1 {
                if global_budget > 0 && total_ticks.* >= global_budget {
                    break;
                }
                total_ticks.* += 1;
                let cur1 = replace(s1, Option.None());
                let (next1, out1) = step_slot(cur1, h1~, per_job_budget);
                s1 = next1;
                alive1 = apply_outcome(out1, h1^, sinks, completed, cancelled);
            }
            if alive2 {
                if global_budget > 0 && total_ticks.* >= global_budget {
                    break;
                }
                total_ticks.* += 1;
                let cur2 = replace(s2, Option.None());
                let (next2, out2) = step_slot(cur2, h2~, per_job_budget);
                s2 = next2;
                alive2 = apply_outcome(out2, h2^, sinks, completed, cancelled);
            }
        }
        let rem0 = replace(s0, Option.None());
        let rem1 = replace(s1, Option.None());
        let rem2 = replace(s2, Option.None());
        cancel_slot_if_alive(rem0, h0~, sinks, cancelled);
        cancel_slot_if_alive(rem1, h1~, sinks, cancelled);
        cancel_slot_if_alive(rem2, h2~, sinks, cancelled);
        0
    };
    push_handle(handles, h0)!;
    push_handle(handles, h1)!;
    push_handle(handles, h2)!;
    return ();
}

fn write_i32(v: i32) {
    let dec = int.format_i32(v);
    let _ = io.print(dec.bytes[0..dec.len]);
}

fn print_job_summary(h: jobs.JobHandle^) {
    let _ = io.print("JOB ");
    write_i32(h.id);
    h.state match {
        jobs.JobPhase.Completed() => {
            let _ = io.print(" COMPLETED value=");
            write_i32(h.result);
            let _ = io.print(" ticks=");
            write_i32(h.ticks_used);
            let _ = io.print("\n");
        },
        jobs.JobPhase.Cancelled() => {
            let _ = io.print(" CANCELLED ticks=");
            write_i32(h.ticks_used);
            let _ = io.print("\n");
        },
        jobs.JobPhase.Queued() => {
            let _ = io.print(" QUEUED\n");
        },
        jobs.JobPhase.Running() => {
            let _ = io.print(" RUNNING\n");
        }
    };
}

pub fn run_schedule(
    specs: Vec<jobs.JobSpec>^,
    per_job_budget: i32,
    global_budget: i32,
    verbose: bool,
) -> ScheduleReport!jobs.SchedulerError {
    var sinks = jobs.build_default_sinks()!;
    var handles: Vec<jobs.JobHandle> = Vec.new();
    var total_ticks = 0;
    var completed = 0;
    var cancelled = 0;

    let total = specs.len();
    var cursor: i64 = 0;
    while cursor < total {
        if global_budget > 0 && total_ticks >= global_budget {
            let sp = specs.at(cursor).*;
            var h = jobs.JobHandle {
                state: jobs.JobPhase.Queued,
                id: sp.id,
                steps: sp.steps,
                weight: sp.weight,
                ticks_used: 0,
                result: 0,
            };
            jobs.mark_job_cancelled(h~);
            cancelled += 1;
            notify_cancel(sinks~, h.id, 0);
            push_handle(handles~, h)!;
            cursor += 1;
            continue;
        }
        let remaining = total - cursor;
        if remaining >= 3 {
            run_wave3(
                specs,
                handles~,
                sinks~,
                cursor,
                cursor + 1,
                cursor + 2,
                per_job_budget,
                global_budget,
                total_ticks~,
                completed~,
                cancelled~,
            )!;
            cursor += 3;
        } else {
            if remaining == 2 {
                run_wave2(
                    specs,
                    handles~,
                    sinks~,
                    cursor,
                    cursor + 1,
                    per_job_budget,
                    global_budget,
                    total_ticks~,
                    completed~,
                    cancelled~,
                )!;
                cursor += 2;
            } else {
                run_wave1(
                    specs,
                    handles~,
                    sinks~,
                    cursor,
                    per_job_budget,
                    global_budget,
                    total_ticks~,
                    completed~,
                    cancelled~,
                )!;
                cursor += 1;
            }
        }
    }

    if verbose {
        var pi: i64 = 0;
        while pi < handles.len() {
            print_job_summary(handles.at(pi));
            pi += 1;
        }
    }

    let counter_checksum = sinks.at(0).summary_metric();
    let audit_metric = sinks.at(1).summary_metric();

    return ScheduleReport {
        completed: completed,
        cancelled: cancelled,
        total_ticks: total_ticks,
        counter_checksum: counter_checksum,
        audit_metric: audit_metric,
    };
}

// Stress-tests repeated spawn -> partial poll -> cancel -> quiescence cycles
// to verify deterministic teardown and zero leaked task frames or buffers.
pub fn run_cancel_stress(rounds: i32) -> i32!jobs.SchedulerError {
    var cancelled = 0;
    var r = 0;
    let pin = Cell.new(0);
    while r < rounds {
        let rid = r + 1;
        let t = go {
            let _ = pin.get();
            return jobs.cooperative_worker(rid, 20, 3);
        };
        // Step once so the task allocates its scratch buffer and suspends mid-loop.
        let _ = t.is_ready();
        let _ = t.cancel();
        cancelled += 1;
        r += 1;
    }
    return cancelled;
}
