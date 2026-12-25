import std.cmp;

// Synchronous Copy-element iteration; callbacks retain their actual caller effects.
pub fn for_each<T: Copy, F: Fn~(T) -> ()>(values: [T]^, callback: F~) {
    var index: i64 = 0;
    while index < values.len() { callback(values[index]); index += 1; }
}

pub fn fold<T: Copy, F: Fn~(T, T) -> T>(values: [T]^, initial: T, callback: F~) -> T {
    var result = initial;
    var index: i64 = 0;
    while index < values.len() { result = callback(result, values[index]); index += 1; }
    return result;
}

pub fn any<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> bool {
    var index: i64 = 0;
    while index < values.len() { if predicate(values[index]) { return true; }; index += 1; }
    return false;
}

pub fn all<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> bool {
    var index: i64 = 0;
    while index < values.len() { if !predicate(values[index]) { return false; }; index += 1; }
    return true;
}

pub fn position<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> i64? {
    var index: i64 = 0;
    while index < values.len() { if predicate(values[index]) { return Option.Some(index); }; index += 1; }
    return Option.None;
}

pub fn find<T: Copy, F: Fn~(T) -> bool>(values: [T]^, predicate: F~) -> T? {
    var index: i64 = 0;
    while index < values.len() { let value = values[index]; if predicate(value) { return Option.Some(value); }; index += 1; }
    return Option.None;
}

// In-place heapsort for Copy slices. Equal elements may change order.
// The caller's comparison must define a consistent strict order.
pub fn sort_unstable_by<T: Copy, F: Fn~(T, T) -> bool>(values: [T]~, less: F~) {
    let length = values.len();
    if length < 2 { return; }
    var start = length / 2;
    while start > 0 {
        start -= 1;
        var root = start;
        while root <= (length - 2) / 2 {
            var child = root * 2 + 1;
            if child + 1 < length && less(values[child], values[child + 1]) { child += 1; }
            if !less(values[root], values[child]) { break; }
            let previous = values[root];
            values[root] = values[child];
            values[child] = previous;
            root = child;
        }
    }
    var end = length;
    while end > 1 {
        end -= 1;
        let previous = values[0];
        values[0] = values[end];
        values[end] = previous;
        if end > 1 {
            var root: i64 = 0;
            while root <= (end - 2) / 2 {
                var child = root * 2 + 1;
                if child + 1 < end && less(values[child], values[child + 1]) { child += 1; }
                if !less(values[root], values[child]) { break; }
                let parent = values[root];
                values[root] = values[child];
                values[child] = parent;
                root = child;
            }
        }
    }
}

// In-place heapsort using the standard `std.cmp.Ord` protocol.
pub fn sort_unstable<T: Copy + cmp.Ord>(values: [T]~) {
    var less = (a: T, b: T) => cmp.is_less(a.cmp(b^));
    sort_unstable_by(values, less~);
}

// Each next result borrows this invocation of the receiver until its last use.
pub trait LendingIterator {
    type Item;
    fn next<@a>(self: Self~a) -> Option<Self.Item^a>;
}

// Copy the yielded item before releasing the receiver loan.
pub fn next_copy<I: LendingIterator>(cursor: I~) -> Option<I.Item> where I.Item: Copy {
    cursor.next() match {
        Option.Some(value) => { return Option::<I.Item>.Some(value.*); },
        Option.None() => { return Option::<I.Item>.None(); }
    };
}

// Explicit closing contract for owning iterators and adapters (`spec/async.md §8`).
// Adapters forward `close(self)` strictly when their upstream implements `Close`,
// never by guessing struct fields.
pub trait Close {
    fn close(self: Self);
}

// Owning and sequential iteration (`spec/async.md §8`).
// `Option.None` means exhaustion; `Option.Some(item)` transfers the yielded item.
// Fallible streams yield `Option<T!E>` so exhaustion stays distinct from errors.
// Implementations may remain purely synchronous or suspend cooperatively.
pub trait Iterator {
    type Item;
    fn next(self: Self~) -> Option<Self.Item>;
}

// Non-allocating synchronous iterator over a borrowed Copy slice.
pub struct SliceIter<@a, T: Copy> {
    values: [T]^a,
    index: i64,
}

pub fn slice_iter<@a, T>(values: [T]^a) -> SliceIter<@a, T> {
    return SliceIter::<@a, T> { values: values, index: 0 };
}

impl<@a, T> Iterator for SliceIter<@a, T> {
    type Item = T;
    fn next(self: Self~) -> Option<T> {
        if self.index >= self.values.len() {
            return Option::<T>.None();
        }
        let value = self.values[self.index];
        self.index += 1;
        return Option::<T>.Some(value);
    }
}

// Drain visits the last stored element first and never allocates on next.
pub struct Drain<T> { items: Vec<T>, }

pub fn drain<T>(items: Vec<T>) -> Drain<T> {
    return Drain::<T> { items: items };
}

impl<T> Iterator for Drain<T> {
    type Item = T;
    fn next(self: Self~) -> Option<T> {
        return self.items.pop();
    }
}

// O(1) owning forward cursor over a Vec<T>'s existing storage.
// Creation takes ownership of the backing buffer with zero extra allocation and
// zero element moves; dropping an unconsumed cursor drops the remaining suffix
// [head..len) in reverse (LIFO) order exactly once before freeing the buffer.
pub struct IntoIter<T> { inner: VecIntoIter<T>, }

pub fn into_iter<T>(items: Vec<T>) -> IntoIter<T> {
    return IntoIter::<T> { inner: items.into_iter() };
}

pub fn into_iter_len<T>(cursor: IntoIter<T>^) -> i64 {
    return cursor.inner.len();
}

impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(self: Self~) -> Option<T> {
        return self.inner.next();
    }
}

// Adapters are lazy, own their complete source and closure callback, and can
// themselves be used as the source of another adapter without an intermediate
// collection. Constructing an adapter never invokes the source or callback;
// actual calls occur on `next()` and propagate suspension per instantiation.
pub struct Map<I: Iterator, F: Fn~(I.Item) -> _> { input: I, callback: F, }

pub fn map<I, F>(input: I, callback: F) -> Map<I, F> {
    return Map::<I, F> { input: input, callback: callback };
}

impl<I, F> Iterator for Map<I, F> {
    type Item = F.Output;
    fn next(self: Self~) -> Option<F.Output> {
        self.input.next() match {
            Option.Some(value) => {
                let cb = self.callback~;
                return Option::<F.Output>.Some(cb(value));
            },
            Option.None() => { return Option::<F.Output>.None(); }
        };
    }
}

impl<I, F> Close for Map<I, F> where I: Close {
    fn close(self: Self) {
        self.input.close();
    }
}

pub struct Filter<I: Iterator, F: Fn~(I.Item^) -> bool> { input: I, predicate: F, }

pub fn filter<I, F>(input: I, predicate: F) -> Filter<I, F> {
    return Filter::<I, F> { input: input, predicate: predicate };
}

impl<I, F> Iterator for Filter<I, F> {
    type Item = I.Item;
    fn next(self: Self~) -> Option<I.Item> {
        while true {
            self.input.next() match {
                Option.Some(value) => {
                    let pred = self.predicate~;
                    if pred(value^) {
                        return Option::<I.Item>.Some(value);
                    }
                },
                Option.None() => { return Option::<I.Item>.None(); }
            };
        }
    }
}

impl<I, F> Close for Filter<I, F> where I: Close {
    fn close(self: Self) {
        self.input.close();
    }
}

pub fn next<I: Iterator>(cursor: I~) -> Option<I.Item> { return cursor.next(); }

pub struct Collected<T> { items: Vec<T>, }

// A failed allocation drops the yielded element, the partial result and the
// remaining source exactly once. Success transfers the complete result.
pub fn collect<I: Iterator>(input: I) -> Collected<I.Item>!() {
    var items: Vec<I.Item> = Vec.new();
    for value in input {
        let length = items.len();
        if length >= items.capacity() {
            if length >= 9223372036854775807 { return .err(()); }
            var next_cap: i64 = 1;
            if length > 4611686018427387903 { next_cap = 9223372036854775807; }
            else if length > 0 { next_cap = length * 2; }
            if !items.reserve(next_cap) { return .err(()); }
        }
        items.try_push(value) match {
            .ok(_) => {},
            .err(_) => { return .err(()); }
        };
    }
    return Collected::<I.Item> { items: items };
}

pub fn for_each_owned<I: Iterator, F: Fn~(I.Item) -> ()>(cursor: I~, callback: F~) {
    for value in cursor {
        callback(value);
    }
}

pub fn for_each_lent<I: LendingIterator, F: for<@a> Fn~(I.Item^a) -> ()>(cursor: I~, callback: F~) {
    while true {
        cursor.next() match {
            Option.Some(value) => { callback(value) },
            Option.None() => { return; }
        };
    }
}

// Transfer the collected storage to its next owning consumer.
pub fn into_vec<T>(values: Collected<T>) -> Vec<T> { return values.items; }

// The accumulator may itself own storage. Each callback consumes its previous
// accumulator and the yielded element, then returns the next complete owner.
pub fn fold_owned<I: Iterator, A, F: Fn~(A, I.Item) -> A>(input: I, initial: A, callback: F~) -> A {
    var result = initial;
    for value in input {
        result = callback(result, value);
    }
    return result;
}
