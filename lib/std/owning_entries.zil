// Indexed storage of complete owning key and value pairs. This preserves
// insertion order; callers choose positions and supply their own key policy.

pub struct Entry<K, V> { pub key: K, pub value: V, }
pub struct OwningEntries<K, V> { items: Vec<Entry<K, V>>, }

fn move_suffix<T>(source: Vec<T>~, destination: Vec<T>~, length: i64) -> i32!() {
    while source.len() > length {
        source.pop() match {
            Option.None() => { return .err(()); },
            Option.Some(value) => { destination.push(value) }
        };
    }
    return 0;
}

fn vec_insert_at<T>(items: Vec<T>~, index: i64, value: T) -> ()!T {
    let length = items.len();
    if index < 0 || index > length || length >= items.capacity() { return .err(value); }
    var suffix: Vec<T> = Vec.new();
    if !suffix.reserve(length - index) { return .err(value); }
    _ = move_suffix::<T>(items, suffix~, index);
    items.push(value);
    _ = move_suffix::<T>(suffix~, items, 0);
    return ();
}

fn vec_remove_at<T>(items: Vec<T>~, index: i64) -> T!() {
    let length = items.len();
    if index < 0 || index >= length { return .err(()); }
    var suffix: Vec<T> = Vec.new();
    if !suffix.reserve(length - index - 1) { return .err(()); }
    while items.len() > index + 1 {
        items.pop() match {
            Option.None() => { return .err(()); },
            Option.Some(value) => { suffix.push(value) }
        };
    }
    items.pop() match {
        Option.None() => { return .err(()); },
        Option.Some(removed) => {
            while suffix.len() > 0 {
                suffix.pop() match {
                    Option.None() => { return .err(()); },
                    Option.Some(value) => { items.push(value) }
                };
            }
            return removed;
        }
    };
}

pub fn new<K, V>() -> OwningEntries<K, V> {
    return OwningEntries::<K, V> { items: Vec.new() };
}

pub fn len<K, V>(entries: OwningEntries<K, V>^) -> i64 {
    return entries.items.len();
}

pub fn reserve<K, V>(entries: OwningEntries<K, V>~, capacity: i64) -> bool {
    return entries.items.reserve(capacity);
}

// A failed push returns the entire Entry to its caller.
pub fn push<K, V>(entries: OwningEntries<K, V>~, entry: Entry<K, V>) -> ()!Entry<K, V> {
    return entries.items.try_push(entry);
}

// Prepares the complete suffix before any owned transfer.
// The caller gets the untouched Entry back on range or allocation failure.
pub fn insert_at<K, V>(entries: OwningEntries<K, V>~, index: i64, entry: Entry<K, V>) -> ()!Entry<K, V> {
    let length = entries.items.len();
    if length >= 4611686018427387903 || !entries.items.reserve(length + 1) { return .err(entry); }
    return vec_insert_at::<Entry<K, V>>(entries.items~, index, entry);
}

// A failed removal leaves all entries in place; success transfers the old
// key and value together after complete suffix preparation.
pub fn remove_at<K, V>(entries: OwningEntries<K, V>~, index: i64) -> Entry<K, V>!() {
    return vec_remove_at::<Entry<K, V>>(entries.items~, index);
}
