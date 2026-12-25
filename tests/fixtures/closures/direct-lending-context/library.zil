import protocol;pub fn next<@a,I:protocol.LendingIterator>(cursor:I~a)->Option<I.Item^a>{return cursor.next();}
