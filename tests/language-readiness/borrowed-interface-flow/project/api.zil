pub trait LendingIterator {
    type Item:Copy;
    fn next<@a>(self:Self~a)->Option<Self.Item^a>;
}
