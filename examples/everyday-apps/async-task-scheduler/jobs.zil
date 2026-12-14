// Job specifications, protocol-tracked job states, heterogeneous event sinks
// (`trait EventSink` + `OwnedDyn<dyn EventSink>`), and cooperative suspending workers.
import std.int

pub enum SchedulerError {
    Allocation,
    TaskSpawn,
    Io,
    InvalidManifest,
}

pub enum JobPhase {
    Queued,
    Running,
    Completed,
    Cancelled,
}

pub struct JobHandle {
    pub state: JobPhase,
    pub id: i32,
    pub steps: i32,
    pub weight: i32,
    pub ticks_used: i32,
    pub result: i32,
}

pub fn make_job_handle(id: i32, steps: i32, weight: i32) -> JobHandle {
    return JobHandle {
        state: JobPhase.Queued,
        id: id,
        steps: steps,
        weight: weight,
        ticks_used: 0,
        result: 0,
    }
}

pub fn mark_job_running(j: JobHandle~)
    contract {
        requires(state(j, JobPhase.Queued));
        provides(state(j, JobPhase.Running));
        effects(invalidates(j));
    }
{
    j.state = JobPhase.Running
}

pub fn mark_job_completed(j: JobHandle~, result: i32)
    contract {
        requires(state(j, JobPhase.Running));
        provides(state(j, JobPhase.Completed));
        effects(invalidates(j));
    }
{
    j.result = result
    j.state = JobPhase.Completed
}

pub fn mark_job_cancelled(j: JobHandle~)
    contract {
        requires(state(j, JobPhase.Queued, JobPhase.Running));
        provides(state(j, JobPhase.Cancelled));
        effects(invalidates(j));
    }
{
    j.state = JobPhase.Cancelled
}

pub fn job_is_active(j: JobHandle^) -> bool
    contract { effects(invalidates()); }
{
    match j.state {
        JobPhase.Running() => { return true },
        JobPhase.Queued() => { return false },
        JobPhase.Completed() => { return false },
        JobPhase.Cancelled() => { return false },
    }
}

pub struct JobSpec {
    pub id: i32,
    pub steps: i32,
    pub weight: i32,
}

pub trait EventSink {
    fn on_complete(self: Self~, job_id: i32, value: i32, ticks: i32) -> i32;
    fn on_cancel(self: Self~, job_id: i32, ticks: i32) -> i32;
    fn summary_metric(self: Self^) -> i32;
}

// Copy sink tracking completed/cancelled counters and accumulated checksum.
pub struct CounterSink {
    pub completed: i32,
    pub cancelled: i32,
    pub checksum: i32,
}

impl EventSink for CounterSink {
    fn on_complete(self: Self~, job_id: i32, value: i32, ticks: i32) -> i32 {
        self.completed += 1
        self.checksum += job_id * 10 + value + ticks
        return self.completed
    }

    fn on_cancel(self: Self~, job_id: i32, ticks: i32) -> i32 {
        self.cancelled += 1
        self.checksum += job_id + ticks
        return self.cancelled
    }

    fn summary_metric(self: Self^) -> i32 {
        return self.checksum
    }
}

// Owning sink recording structured event lines into a Vec<u8>.
pub struct AuditLogSink {
    log: Vec<u8>;
    pub events: i32
}

fn push_byte_bool(dst: Vec<u8>~, b: u8) -> bool {
    let cur = dst.len()
    if cur >= dst.capacity() {
        var next: i64 = 16
        if cur >= 16 { next = cur * 2 }
        if !dst.reserve(next) { return false }
    }
    match dst.try_push(b) {
        .ok(()) => { return true },
        .err(_) => { return false }
    }
}

fn append_bytes(dst: Vec<u8>~, src: [u8]^) -> bool {
    var i: i64 = 0
    while i < src.len() {
        if !push_byte_bool(dst, src[i]) {
            return false
        }
        i += 1
    }
    return true
}

fn append_i32(dst: Vec<u8>~, v: i32) -> bool {
    let dec = int.format_i32(v)
    var i: i64 = 0
    while i < dec.len {
        if !push_byte_bool(dst, dec.bytes[i]) {
            return false
        }
        i += 1
    }
    return true
}

impl EventSink for AuditLogSink {
    fn on_complete(self: Self~, job_id: i32, value: i32, ticks: i32) -> i32 {
        self.events += 1
        let _ = append_bytes(self.log~, "OK#")
        let _ = append_i32(self.log~, job_id)
        let _ = append_bytes(self.log~, "=")
        let _ = append_i32(self.log~, value)
        let _ = append_bytes(self.log~, "@")
        let _ = append_i32(self.log~, ticks)
        let _ = append_bytes(self.log~, ";")
        return self.events
    }

    fn on_cancel(self: Self~, job_id: i32, ticks: i32) -> i32 {
        self.events += 1
        let _ = append_bytes(self.log~, "CANCEL#")
        let _ = append_i32(self.log~, job_id)
        let _ = append_bytes(self.log~, "@")
        let _ = append_i32(self.log~, ticks)
        let _ = append_bytes(self.log~, ";")
        return self.events
    }

    fn summary_metric(self: Self^) -> i32 {
        return self.events * 1000 + i32(self.log.len())
    }
}

pub fn build_default_sinks() -> Vec<OwnedDyn<dyn EventSink>>!SchedulerError {
    var sinks: Vec<OwnedDyn<dyn EventSink>> = Vec.new()
    if !sinks.reserve(2) {
        return SchedulerError.Allocation
    }
    match owned_dyn::<dyn EventSink>(CounterSink { completed: 0, cancelled: 0, checksum: 0 }) {
        .err(_) => { return SchedulerError.Allocation },
        .ok(counter) => {
            match sinks.try_push(counter) {
                .err(_) => { return SchedulerError.Allocation },
                .ok(()) => {}
            }
        }
    }
    var buf: Vec<u8> = Vec.new()
    if !buf.reserve(128) {
        return SchedulerError.Allocation
    }
    match owned_dyn::<dyn EventSink>(AuditLogSink { log: buf, events: 0 }) {
        .err(_) => { return SchedulerError.Allocation },
        .ok(audit) => {
            match sinks.try_push(audit) {
                .err(_) => { return SchedulerError.Allocation },
                .ok(()) => {}
            }
        }
    }
    return sinks
}

// Cooperative suspending helper performing one unit of work and yielding.
// Used by `cooperative_worker` to exercise multi-frame task suspension and
// deterministic `defer` unwind on cancellation.
fn run_work_step(acc: i32~, step: i32, weight: i32) {
    acc.* += (step + 1) * weight
    task_yield()
}

// Transfer-safe cooperative worker: owns a scratch Vec<u8> to prove
// deterministic single-drop cleanup on both normal completion and mid-flight cancel.
pub fn cooperative_worker(job_id: i32, steps: i32, weight: i32) -> i32 {
    var scratch: Vec<u8> = Vec.new()
    let _ = scratch.reserve(16)
    let _ = scratch.try_push(u8(65 + (job_id % 26)))
    var acc = i32(scratch.len()) - 1
    var step = 0
    while step < steps {
        run_work_step(acc~, step, weight)
        step += 1
    }
    return acc + job_id
}

fn trim_slice(s: [u8]^) -> [u8]^ {
    var lo: i64 = 0
    var hi: i64 = s.len()
    while lo < hi && (s[lo] == 32u8 || s[lo] == 9u8 || s[lo] == 13u8) {
        lo += 1
    }
    while hi > lo && (s[hi - 1] == 32u8 || s[hi - 1] == 9u8 || s[hi - 1] == 13u8) {
        hi -= 1
    }
    return s[lo..hi]
}

pub fn parse_manifest_line(line: [u8]^, default_id: i32) -> Option<JobSpec>!SchedulerError {
    let trimmed = trim_slice(line)
    if trimmed.len() == 0 || trimmed[0] == 35u8 {
        return Option.None()
    }
    // Format: "<steps> <weight>" or "<id> <steps> <weight>"
    var fields: Vec<i32> = Vec.new()
    var i: i64 = 0
    while i < trimmed.len() {
        while i < trimmed.len() && (trimmed[i] == 32u8 || trimmed[i] == 9u8) {
            i += 1
        }
        if i >= trimmed.len() {
            break
        }
        let start = i
        while i < trimmed.len() && trimmed[i] != 32u8 && trimmed[i] != 9u8 {
            i += 1
        }
        match int.parse_i32(trimmed[start..i]) {
            .err(_) => { return SchedulerError.InvalidManifest },
            .ok(val) => {
                let next = fields.len() + 1
                if !fields.reserve(next) {
                    return SchedulerError.Allocation
                }
                match fields.try_push(val) {
                    .err(_) => { return SchedulerError.Allocation },
                    .ok(()) => {}
                }
            }
        }
    }
    let count = fields.len()
    if count == 2 {
        let steps = fields.at(0).*
        let weight = fields.at(1).*
        if steps < 0 || weight < 0 {
            return SchedulerError.InvalidManifest
        }
        return Option.Some(JobSpec { id: default_id, steps: steps, weight: weight })
    }
    if count == 3 {
        let id = fields.at(0).*
        let steps = fields.at(1).*
        let weight = fields.at(2).*
        if id <= 0 || steps < 0 || weight < 0 {
            return SchedulerError.InvalidManifest
        }
        return Option.Some(JobSpec { id: id, steps: steps, weight: weight })
    }
    return SchedulerError.InvalidManifest
}
