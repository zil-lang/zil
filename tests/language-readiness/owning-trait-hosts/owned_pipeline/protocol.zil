pub enum Error { Allocation, Requested, }
pub trait LendingIterator {
    type Item;
    fn next<@a>(self:Self~a)->Option<Self.Item^a>;
}
pub trait Tag { fn tag(self:Self^)->i64; }
pub trait Duplicate {
    fn duplicate(self:Self^)->Self;
    fn try_duplicate(self:Self^,fail:bool)->Self!Error;
}
