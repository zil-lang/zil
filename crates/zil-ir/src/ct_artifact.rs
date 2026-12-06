//! Minimal compile-time scalar and syntax-category tags shared with `zil-check`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtScalarTy {
    Unit,
    Bool,
    U8,
    U16,
    U32,
    I8,
    I16,
    Isize,
    I32,
    I64,
    U64,
    Usize,
    F32,
    F64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtSyntaxCategory {
    Expr,
    Type,
    StmtList,
    ItemList,
}
