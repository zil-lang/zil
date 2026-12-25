// Fixed memory buffered POSIX I/O. Failed flush retains the unwritten suffix;
// retry never writes an already acknowledged prefix. Drop closes the file and
// abandons pending bytes. Call finish to observe write errors before cleanup.
import std.io;
pub struct Reader { file: io.File, block: [u8; 64], begin: i64, end: i64, eof: bool, }
pub struct Writer { file: io.File, block: [u8; 64], used: i64, }
pub fn reader(file: io.File) -> Reader { return Reader { file: file, block: io.empty_buffer(), begin: 0, end: 0, eof: false }; }
pub fn writer(file: io.File) -> Writer { return Writer { file: file, block: io.empty_buffer(), used: 0 }; }
pub fn pending(value: Writer^) -> i64 { return value.used; }
pub fn buffered(value: Reader^) -> i64 { return value.end - value.begin; }
pub fn read_byte(value: Reader~) -> Option<u8>!io.Error {
    if value.begin == value.end {
        if value.eof { return Option::<u8>.None(); }
        let result = io.read_chunk(value.file^, value.block~)!;
        value.begin = 0;
        value.end = result.count;
        value.eof = result.eof;
        if result.eof { return Option::<u8>.None(); }
    }
    let byte = value.block[value.begin];
    value.begin += 1;
    return Option::<u8>.Some(byte);
}
// A positive count may be smaller than the output window. A zero-length window
// does not touch the file; zero with a nonempty window means EOF.
pub fn read(value: Reader~, output: [u8]~) -> i64!io.Error {
    var at: i64 = 0;
    while at < output.len() {
        read_byte(value)! match {
            Option.None() => { break; },
            Option.Some(byte) => { output[at] = byte; at += 1; }
        };
        if value.begin == value.end { break; }
    }
    return at;
}
pub fn flush(value: Writer~) -> ()!io.Error {
    while value.used > 0 {
        let count = io.write_chunk(value.file^, value.block^, value.used)!;
        value.used -= count;
        var at: i64 = 0;
        while at < value.used { value.block[at] = value.block[at + count]; at += 1; }
    }
    return ();
}
pub fn write_byte(value: Writer~, byte: u8) -> ()!io.Error {
    if value.used == 64 { flush(value)!; }
    value.block[value.used] = byte;
    value.used += 1;
    return ();
}
// A partial successful count tells the caller exactly how much input was
// accepted. An error occurs only before accepting any new input. The caller may
// retry the remaining suffix after handling a flush error.
pub fn write(value: Writer~, source: [u8]^) -> i64!io.Error {
    if source.len() == 0 { return i64(0); }
    if value.used == 64 { flush(value)!; }
    var count = 64 - value.used;
    if count > source.len() { count = source.len(); }
    var at: i64 = 0;
    while at < count { value.block[value.used] = source[at]; value.used += 1; at += 1; }
    return count;
}
// Failure returns the actual writer, with its descriptor and unwritten bytes.
// No hidden final write happens while destroying a writer.
pub struct Finished { file: io.File, }
pub fn into_file(value: Finished) -> io.File { return value.file; }
pub fn finish(value: Writer) -> Finished!Writer {
    var owned = value;
    flush(owned~) match { .err(_) => { return .err(owned); }, .ok(_) => { return Finished { file: owned.file }; } };
}

// Unified buffered reading protocol shared across memory, file, and colorless
// suspending network sources. `fill` borrows buffered bytes tied to `self~a`;
// an empty slice signals EOF. `consume` commits progress synchronously without
// performing I/O.
pub trait BufSource {
    fn fill<@a>(self: Self~a) -> [u8]^a!io.Error;
    fn consume(self: Self~, n: i64) with sync;
}

impl BufSource for Reader {
    fn fill<@a>(self: Self~a) -> [u8]^a!io.Error {
        if self.begin == self.end {
            if self.eof {
                return self.block[0..0]^;
            }
            let result = io.read_chunk(self.file^, self.block~)!;
            self.begin = 0;
            self.end = result.count;
            self.eof = result.eof;
            if result.eof {
                return self.block[0..0]^;
            }
        }
        return self.block[self.begin..self.end]^;
    }

    fn consume(self: Self~, n: i64) with sync {
        var step = n;
        if step < 0 {
            step = 0;
        }
        let avail = self.end - self.begin;
        if step > avail {
            step = avail;
        }
        self.begin += step;
    }
}

// Zero-copy purely synchronous memory buffered source. Setting `max_chunk > 0`
// bounds each `fill` window to exercise short-read chunking through the same
// generic consumer as network or file sources.
pub struct MemoryBufReader<@m> {
    data: [u8]^m,
    pos: i64,
    filled_end: i64,
    max_chunk: i64,
}

pub fn memory_reader<@m>(data: [u8]^m) -> MemoryBufReader<@m> with sync {
    return MemoryBufReader::<@m> { data: data, pos: 0, filled_end: 0, max_chunk: 0 };
}

pub fn memory_reader_chunked<@m>(data: [u8]^m, max_chunk: i64) -> MemoryBufReader<@m> with sync {
    return MemoryBufReader::<@m> { data: data, pos: 0, filled_end: 0, max_chunk: max_chunk };
}

pub fn memory_remaining<@m>(value: MemoryBufReader<@m>^) -> i64 with sync {
    return value.data.len() - value.pos;
}

impl<@m> BufSource for MemoryBufReader<@m> {
    fn fill<@a>(self: Self~a) -> [u8]^a!io.Error {
        let total = self.data.len();
        if self.pos >= total {
            self.filled_end = total;
            return self.data[total..total]^;
        }
        if self.pos == self.filled_end {
            var end = total;
            if self.max_chunk > 0 && self.max_chunk < end - self.pos {
                end = self.pos + self.max_chunk;
            }
            self.filled_end = end;
        }
        return self.data[self.pos..self.filled_end]^;
    }

    fn consume(self: Self~, n: i64) with sync {
        var step = n;
        if step < 0 {
            step = 0;
        }
        var avail = self.filled_end - self.pos;
        if avail < 0 {
            avail = 0;
        }
        if step > avail {
            step = avail;
        }
        self.pos += step;
    }
}

// Streams chunks from any `BufSource` into a borrowing callback. Progress is
// committed only after each callback step returns; returning `false` stops
// immediately after committing that chunk.
pub fn for_each_chunk<S: BufSource, F: for<@a> Fn~([u8]^a) -> bool>(
    source: S~,
    callback: F~,
) -> i64!io.Error {
    var total: i64 = 0;
    loop {
        let chunk = source.fill()!;
        let n = chunk.len();
        if n == 0 {
            break;
        }
        let keep_going = callback(chunk);
        source.consume(n);
        total += n;
        if !keep_going {
            break;
        }
    }
    return total;
}

// Reads bytes up to and including `delim` (or EOF) from any `BufSource`,
// committing only completed chunks and the matched prefix; if `Capacity` or
// `Allocation` fails on the current chunk, that chunk remains unread.
pub fn read_until_byte<S: BufSource>(
    source: S~,
    delim: u8,
    byte_limit: i64,
) -> Vec<u8>!io.Error {
    if byte_limit < 0 {
        return .err(io.Error.Capacity);
    }
    var out: Vec<u8> = Vec.new();
    loop {
        let chunk = source.fill()!;
        let n = chunk.len();
        if n == 0 {
            break;
        }
        var take: i64 = 0;
        var found = false;
        var err_kind: i32 = 0;
        while take < n {
            let b = chunk[take];
            let length = out.len();
            if length >= byte_limit {
                err_kind = 1;
                break;
            }
            if length >= out.capacity() {
                let cap = out.capacity();
                var next: i64 = 64;
                if cap > byte_limit / 2 {
                    next = byte_limit;
                } else if cap * 2 > 64 {
                    next = cap * 2;
                }
                if next > byte_limit {
                    next = byte_limit;
                }
                if !out.reserve(next) {
                    err_kind = 2;
                    break;
                }
            }
            out.try_push(b) match {
                .ok(_) => {},
                .err(_) => {
                    err_kind = 2;
                    break;
                }
            };
            take += 1;
            if b == delim {
                found = true;
                break;
            }
        }
        if err_kind == 1 {
            return .err(io.Error.Capacity);
        }
        if err_kind == 2 {
            return .err(io.Error.Allocation);
        }
        source.consume(take);
        if found {
            break;
        }
    }
    return out;
}

// Drains all remaining bytes from any `BufSource` up to `byte_limit`,
// committing only completed chunks; if `Capacity` or `Allocation` fails on
// the current chunk, that chunk remains unread.
pub fn read_all<S: BufSource>(source: S~, byte_limit: i64) -> Vec<u8>!io.Error {
    if byte_limit < 0 {
        return .err(io.Error.Capacity);
    }
    var out: Vec<u8> = Vec.new();
    loop {
        let chunk = source.fill()!;
        let n = chunk.len();
        if n == 0 {
            break;
        }
        let length = out.len();
        if length > byte_limit - n {
            return .err(io.Error.Capacity);
        }
        let needed = length + n;
        if needed > out.capacity() {
            var next = out.capacity();
            if next < 64 {
                next = 64;
            }
            while next < needed {
                if next > byte_limit / 2 {
                    next = byte_limit;
                    break;
                }
                next *= 2;
            }
            if next > byte_limit {
                next = byte_limit;
            }
            if !out.reserve(next) {
                return .err(io.Error.Allocation);
            }
        }
        var at: i64 = 0;
        var alloc_failed = false;
        while at < n {
            out.try_push(chunk[at]) match {
                .ok(_) => {},
                .err(_) => {
                    alloc_failed = true;
                    break;
                }
            };
            at += 1;
        }
        if alloc_failed {
            return .err(io.Error.Allocation);
        }
        source.consume(at);
    }
    return out;
}

