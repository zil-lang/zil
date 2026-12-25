// Standard nominal equality, total ordering, and hashing protocols (`spec/traits.md §8.2`).
pub enum Ordering { Less, Equal, Greater, }

pub fn is_less(order: Ordering) -> bool {
    order match {
        Ordering.Less() => { return true; },
        _ => { return false; }
    };
}

pub fn is_equal(order: Ordering) -> bool {
    order match {
        Ordering.Equal() => { return true; },
        _ => { return false; }
    };
}

pub fn is_greater(order: Ordering) -> bool {
    order match {
        Ordering.Greater() => { return true; },
        _ => { return false; }
    };
}

pub trait Eq {
    fn eq(self: Self^, other: Self^) -> bool;
}

pub trait Ord: Eq {
    fn cmp(self: Self^, other: Self^) -> Ordering;
}

pub trait Hash {
    fn hash(self: Self^) -> i64;
}

fn mix_u64(raw: u64) -> i64 {
    var x = raw;
    x = x |^ (x >> 33u64);
    x = x |^ (x >> 17u64);
    return i64(x & 9223372036854775807u64);
}

impl Eq for bool {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for bool {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* == other.* { return Ordering.Equal(); }
        if !self.* { return Ordering.Less(); }
        return Ordering.Greater();
    }
}
impl Hash for bool {
    fn hash(self: Self^) -> i64 {
        if self.* { return 1; }
        return 0;
    }
}

impl Eq for i8 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for i8 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for i8 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for i16 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for i16 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for i16 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for i32 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for i32 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for i32 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for i64 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for i64 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for i64 {
    fn hash(self: Self^) -> i64 { return self.*; }
}

impl Eq for isize {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for isize {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for isize {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for u8 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for u8 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for u8 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for u16 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for u16 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for u16 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for u32 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for u32 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for u32 {
    fn hash(self: Self^) -> i64 { return i64(self.*); }
}

impl Eq for u64 {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for u64 {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for u64 {
    fn hash(self: Self^) -> i64 { return mix_u64(self.*); }
}

impl Eq for usize {
    fn eq(self: Self^, other: Self^) -> bool { return self.* == other.*; }
}
impl Ord for usize {
    fn cmp(self: Self^, other: Self^) -> Ordering {
        if self.* < other.* { return Ordering.Less(); }
        if self.* > other.* { return Ordering.Greater(); }
        return Ordering.Equal();
    }
}
impl Hash for usize {
    fn hash(self: Self^) -> i64 { return mix_u64(u64(self.*)); }
}
