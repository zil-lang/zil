//! Single declarative surface-syntax <-> named-node table (`zil_scope.md §2.5`, `zil_async.md §2`).
//!
//! Every surface operator/sigil spelling in ZIL lives here once and drives:
//! 1. Lexer & parser operator tables (longest-match tokens, fixity, precedence).
//! 2. Canonical AST printing (`crate::print`).
//! 3. Parser-based syntax migration (`crate::fix` / `zil fix`).
//! 4. Semantic diagnostics (describing nodes by meaning and rendering surface forms from this table).

use crate::ast::{AssignOp, BinaryOp};
use crate::token::Symbol;

/// Semantic node family referenced by parser, printer, migrator, and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NodeForm {
    // Type forms (§2.1, §2.2, §2.5, §4.4)
    RefShared,
    RefUnique,
    ScopePtr,
    Optional,
    ErrorUnion,
    RawPtrRead,
    RawPtrWrite,
    ScopeParam,
    ForScope,
    AnonymousBound,
    CallableShared,
    CallableExclusive,
    CallableOnce,
    PostfixMatch,

    // Expression forms (§2.2, §2.3, §2.5, §2.6, §4.4)
    BorrowShared,
    BorrowUnique,
    Deref,
    Place,
    AddrOfRead,
    AddrOfWrite,
    Propagate,
    OptionalChainDot,
    OptionalChainIndex,
    Coalesce,
    CoalesceAssign,
    Not,
    Neg,
    Xor,
    XorAssign,

    // Scope, contract, async & extension forms (§2.2, §2.5, async §2)
    ScopeStruct,
    Merge,
    AccessRead,
    AccessWrite,
    Contract,
    ContractSync,
    Go,
    Select,
    SyncBlock,
    SerialBlock,
    SyntaxExt,

    // Pattern forms (§2.3)
    BindRefShared,
    BindRefUnique,
    BindSome,

    // Core arithmetic, bitwise, comparison, logic & pipeline forms
    Pipeline,
    Or,
    And,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    Range,
    RangeInclusive,
    BitOr,
    BitAnd,
    ShiftLeft,
    ShiftRight,
    Add,
    Subtract,
    AddWrapping,
    SubtractWrapping,
    Multiply,
    Divide,
    Remainder,
    MultiplyWrapping,
    AssignSet,
    AssignAdd,
    AssignSubtract,
    AssignMultiply,
    AssignDivide,
    AssignRemainder,
    AssignBitAnd,
    AssignBitOr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixity {
    Prefix,
    Postfix,
    InfixLeft,
    InfixRight,
    InfixNonAssoc,
    Statement,
    Clause,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SyntaxEntry {
    pub form: NodeForm,
    /// Canonical ZIL 2.0 surface spelling.
    pub surface: &'static str,
    /// Legacy 1.5 spelling, if replaced by ZIL 2.0.
    pub legacy_surface: Option<&'static str>,
    /// Semantic node name from `zil_scope.md §2.5` / `zil_async.md §2`.
    pub node_name: &'static str,
    /// Human-readable semantic description for diagnostics.
    pub description: &'static str,
    /// Migration hint shown when legacy spelling is encountered.
    pub migration_hint: Option<&'static str>,
    pub fixity: Fixity,
    /// Expression precedence (0 for non-infix forms).
    pub precedence: u8,
}

/// Complete, single-source-of-truth table of ZIL surface syntax <-> named nodes.
pub const SYNTAX_TABLE: &[SyntaxEntry] = &[
    // --- Types ---
    SyntaxEntry {
        form: NodeForm::RefShared,
        surface: "^",
        legacy_surface: Some("&"),
        node_name: "Ref{unique: false}",
        description: "shared borrow type",
        migration_hint: Some("use postfix `T^` (or `T^a`) instead of `&T`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::RefUnique,
        surface: "~",
        legacy_surface: Some("&mut"),
        node_name: "Ref{unique: true}",
        description: "exclusive borrow type",
        migration_hint: Some("use postfix `T~` (or `T~a`) instead of `&mut T`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::ScopePtr,
        surface: "@",
        legacy_surface: Some("Desc"),
        node_name: "ScopePtr",
        description: "scope pointer type",
        migration_hint: Some("use postfix `T@` (or `T@p`) for a scope pointer"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Optional,
        surface: "?",
        legacy_surface: None,
        node_name: "Optional",
        description: "optional type",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::ErrorUnion,
        surface: "!",
        legacy_surface: Some("!"),
        node_name: "ErrorUnion{ok, err}",
        description: "error union type (ok!err)",
        migration_hint: Some("write success type first: `T!E` instead of `E!T`"),
        fixity: Fixity::InfixNonAssoc,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::RawPtrRead,
        surface: "^&",
        legacy_surface: Some("Address"),
        node_name: "RawPtr{write: false}",
        description: "read-only raw pointer type",
        migration_hint: Some("use postfix `T^&` for a read-only raw pointer"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::RawPtrWrite,
        surface: "~&",
        legacy_surface: Some("Address"),
        node_name: "RawPtr{write: true}",
        description: "read-write raw pointer type",
        migration_hint: Some("use postfix `T~&` for a read-write raw pointer"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::ScopeParam,
        surface: "@",
        legacy_surface: Some("life"),
        node_name: "ScopeParam",
        description: "scope parameter",
        migration_hint: Some("use `<@a>` instead of `<life a>` and `@a` instead of `'a`"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::ForScope,
        surface: "for<@",
        legacy_surface: Some("for<life"),
        node_name: "ForScope",
        description: "higher-ranked scope quantifier",
        migration_hint: Some("use `for<@a>` instead of `for<life a>`"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AnonymousBound,
        surface: "#",
        legacy_surface: Some("impl"),
        node_name: "AnonymousBound",
        description: "prefix anonymous static trait bound",
        migration_hint: Some("use `#Trait` instead of `impl Trait` in type position"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::CallableShared,
        surface: "Fn^",
        legacy_surface: Some("Fn"),
        node_name: "Callable{mode: Shared}",
        description: "shared callable protocol",
        migration_hint: Some("use `Fn^(A) -> R` for shared callables"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::CallableExclusive,
        surface: "Fn~",
        legacy_surface: Some("FnMut"),
        node_name: "Callable{mode: Exclusive}",
        description: "exclusive repeatable callable protocol",
        migration_hint: Some("use `Fn~(A) -> R` instead of `FnMut(A) -> R`"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::CallableOnce,
        surface: "Fn",
        legacy_surface: Some("FnOnce"),
        node_name: "Callable{mode: Once}",
        description: "consuming callable protocol",
        migration_hint: Some("use `Fn(A) -> R` instead of `FnOnce(A) -> R`"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::PostfixMatch,
        surface: "match",
        legacy_surface: Some("match"),
        node_name: "Match",
        description: "postfix value match expression",
        migration_hint: Some(
            "use postfix `value match { ... }` instead of prefix `match value { ... }`",
        ),
        fixity: Fixity::Postfix,
        precedence: 1,
    },
    // --- Expressions ---
    SyntaxEntry {
        form: NodeForm::BorrowShared,
        surface: "^",
        legacy_surface: Some("&"),
        node_name: "Borrow{unique: false}",
        description: "shared borrow expression",
        migration_hint: Some("use postfix `x^` instead of `&x`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::BorrowUnique,
        surface: "~",
        legacy_surface: Some("&mut"),
        node_name: "Borrow{unique: true}",
        description: "exclusive borrow expression",
        migration_hint: Some("use postfix `x~` instead of `&mut x`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Deref,
        surface: ".*",
        legacy_surface: Some("*"),
        node_name: "Deref",
        description: "dereference expression",
        migration_hint: Some("use postfix `x.*` instead of `*x`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Place,
        surface: "@",
        legacy_surface: None,
        node_name: "Place",
        description: "scope placement expression",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AddrOfRead,
        surface: ".^&",
        legacy_surface: None,
        node_name: "AddrOf{write: false}",
        description: "read-only raw address-of expression",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AddrOfWrite,
        surface: ".~&",
        legacy_surface: None,
        node_name: "AddrOf{write: true}",
        description: "read-write raw address-of expression",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Propagate,
        surface: "!",
        legacy_surface: Some("?"),
        node_name: "Propagate",
        description: "fallible propagation expression",
        migration_hint: Some("use postfix `x!` instead of `x?` to propagate errors or none"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::OptionalChainDot,
        surface: "?.",
        legacy_surface: None,
        node_name: "OptionalChain",
        description: "optional member/method chain",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::OptionalChainIndex,
        surface: "?[",
        legacy_surface: None,
        node_name: "OptionalChain",
        description: "optional index chain",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Coalesce,
        surface: "??",
        legacy_surface: None,
        node_name: "Coalesce",
        description: "null/error coalescing expression",
        migration_hint: None,
        fixity: Fixity::InfixRight,
        precedence: 5,
    },
    SyntaxEntry {
        form: NodeForm::CoalesceAssign,
        surface: "??=",
        legacy_surface: None,
        node_name: "CoalesceAssign",
        description: "coalescing assignment statement",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Not,
        surface: "!",
        legacy_surface: Some("~"),
        node_name: "Not",
        description: "boolean logical not / integer bitwise complement",
        migration_hint: Some("use `!x` instead of `~x` for bitwise complement"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Neg,
        surface: "-",
        legacy_surface: None,
        node_name: "Neg",
        description: "numeric negation",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Xor,
        surface: "|^",
        legacy_surface: Some("^"),
        node_name: "Xor",
        description: "bitwise exclusive-or",
        migration_hint: Some("use `a |^ b` instead of `a ^ b` (`^` is shared borrow)"),
        fixity: Fixity::InfixLeft,
        precedence: 8,
    },
    SyntaxEntry {
        form: NodeForm::XorAssign,
        surface: "|^=",
        legacy_surface: Some("^="),
        node_name: "XorAssign",
        description: "bitwise exclusive-or assignment",
        migration_hint: Some("use `a |^= b` instead of `a ^= b`"),
        fixity: Fixity::Statement,
        precedence: 0,
    },
    // --- Scope, Contract, Async & Extension ---
    SyntaxEntry {
        form: NodeForm::ScopeStruct,
        surface: "struct @",
        legacy_surface: None,
        node_name: "ScopeStruct",
        description: "scope-owning struct declaration",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Merge,
        surface: "@",
        legacy_surface: None,
        node_name: "Merge",
        description: "merge block expression",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AccessRead,
        surface: "^",
        legacy_surface: None,
        node_name: "Access{read}",
        description: "shared scope access permission",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AccessWrite,
        surface: "~",
        legacy_surface: None,
        node_name: "Access{write}",
        description: "exclusive scope access permission",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Contract,
        surface: "with",
        legacy_surface: Some("contract"),
        node_name: "Contract",
        description: "function or type contract clause",
        migration_hint: Some("use `with ...` contract clauses instead of `contract { ... }`"),
        fixity: Fixity::Clause,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::ContractSync,
        surface: "with sync",
        legacy_surface: None,
        node_name: "Contract{sync}",
        description: "non-suspending contract clause",
        migration_hint: None,
        fixity: Fixity::Clause,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Go,
        surface: "go",
        legacy_surface: None,
        node_name: "Go",
        description: "task spawn expression",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::Select,
        surface: "select",
        legacy_surface: None,
        node_name: "Select",
        description: "concurrent race selection expression",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::SyncBlock,
        surface: "sync",
        legacy_surface: None,
        node_name: "SyncBlock",
        description: "non-suspending block expression",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::SerialBlock,
        surface: "serial",
        legacy_surface: None,
        node_name: "SerialBlock",
        description: "lexical serial scope executor block expression",
        migration_hint: None,
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::SyntaxExt,
        surface: "#",
        legacy_surface: Some("!"),
        node_name: "SyntaxExt",
        description: "syntax extension invocation",
        migration_hint: Some("use `#name { ... }` instead of `name! { ... }`"),
        fixity: Fixity::Prefix,
        precedence: 0,
    },
    // --- Patterns ---
    SyntaxEntry {
        form: NodeForm::BindRefShared,
        surface: "^",
        legacy_surface: Some("ref"),
        node_name: "BindRef{unique: false}",
        description: "shared borrow pattern binding",
        migration_hint: Some("use postfix `p^` instead of `ref p`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::BindRefUnique,
        surface: "~",
        legacy_surface: Some("ref mut"),
        node_name: "BindRef{unique: true}",
        description: "exclusive borrow pattern binding",
        migration_hint: Some("use postfix `p~` instead of `ref mut p`"),
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::BindSome,
        surface: "?",
        legacy_surface: None,
        node_name: "BindSome",
        description: "non-empty optional pattern binding",
        migration_hint: None,
        fixity: Fixity::Postfix,
        precedence: 0,
    },
    // --- Binary & Assignment Operators ---
    SyntaxEntry {
        form: NodeForm::Pipeline,
        surface: "|>",
        legacy_surface: None,
        node_name: "Pipeline",
        description: "pipeline application",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 1,
    },
    SyntaxEntry {
        form: NodeForm::Or,
        surface: "||",
        legacy_surface: None,
        node_name: "Or",
        description: "logical or",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 2,
    },
    SyntaxEntry {
        form: NodeForm::And,
        surface: "&&",
        legacy_surface: None,
        node_name: "And",
        description: "logical and",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 3,
    },
    SyntaxEntry {
        form: NodeForm::Equal,
        surface: "==",
        legacy_surface: None,
        node_name: "Equal",
        description: "equality comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::NotEqual,
        surface: "!=",
        legacy_surface: None,
        node_name: "NotEqual",
        description: "inequality comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::Less,
        surface: "<",
        legacy_surface: None,
        node_name: "Less",
        description: "less-than comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::LessEqual,
        surface: "<=",
        legacy_surface: None,
        node_name: "LessEqual",
        description: "less-than-or-equal comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::Greater,
        surface: ">",
        legacy_surface: None,
        node_name: "Greater",
        description: "greater-than comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::GreaterEqual,
        surface: ">=",
        legacy_surface: None,
        node_name: "GreaterEqual",
        description: "greater-than-or-equal comparison",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 4,
    },
    SyntaxEntry {
        form: NodeForm::Range,
        surface: "..",
        legacy_surface: None,
        node_name: "Range",
        description: "half-open range",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 6,
    },
    SyntaxEntry {
        form: NodeForm::RangeInclusive,
        surface: "..=",
        legacy_surface: None,
        node_name: "RangeInclusive",
        description: "inclusive range",
        migration_hint: None,
        fixity: Fixity::InfixNonAssoc,
        precedence: 6,
    },
    SyntaxEntry {
        form: NodeForm::BitOr,
        surface: "|",
        legacy_surface: None,
        node_name: "BitOr",
        description: "bitwise or",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 7,
    },
    SyntaxEntry {
        form: NodeForm::BitAnd,
        surface: "&",
        legacy_surface: None,
        node_name: "BitAnd",
        description: "bitwise and",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 9,
    },
    SyntaxEntry {
        form: NodeForm::ShiftLeft,
        surface: "<<",
        legacy_surface: None,
        node_name: "ShiftLeft",
        description: "left bit shift",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 10,
    },
    SyntaxEntry {
        form: NodeForm::ShiftRight,
        surface: ">>",
        legacy_surface: None,
        node_name: "ShiftRight",
        description: "right bit shift",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 10,
    },
    SyntaxEntry {
        form: NodeForm::Add,
        surface: "+",
        legacy_surface: None,
        node_name: "Add",
        description: "checked addition",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 11,
    },
    SyntaxEntry {
        form: NodeForm::Subtract,
        surface: "-",
        legacy_surface: None,
        node_name: "Subtract",
        description: "checked subtraction",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 11,
    },
    SyntaxEntry {
        form: NodeForm::AddWrapping,
        surface: "+%",
        legacy_surface: None,
        node_name: "AddWrapping",
        description: "wrapping addition",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 11,
    },
    SyntaxEntry {
        form: NodeForm::SubtractWrapping,
        surface: "-%",
        legacy_surface: None,
        node_name: "SubtractWrapping",
        description: "wrapping subtraction",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 11,
    },
    SyntaxEntry {
        form: NodeForm::Multiply,
        surface: "*",
        legacy_surface: None,
        node_name: "Multiply",
        description: "checked multiplication",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 12,
    },
    SyntaxEntry {
        form: NodeForm::Divide,
        surface: "/",
        legacy_surface: None,
        node_name: "Divide",
        description: "checked division",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 12,
    },
    SyntaxEntry {
        form: NodeForm::Remainder,
        surface: "%",
        legacy_surface: None,
        node_name: "Remainder",
        description: "checked remainder",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 12,
    },
    SyntaxEntry {
        form: NodeForm::MultiplyWrapping,
        surface: "*%",
        legacy_surface: None,
        node_name: "MultiplyWrapping",
        description: "wrapping multiplication",
        migration_hint: None,
        fixity: Fixity::InfixLeft,
        precedence: 12,
    },
    SyntaxEntry {
        form: NodeForm::AssignSet,
        surface: "=",
        legacy_surface: None,
        node_name: "Assign",
        description: "assignment",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignAdd,
        surface: "+=",
        legacy_surface: None,
        node_name: "AssignAdd",
        description: "add-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignSubtract,
        surface: "-=",
        legacy_surface: None,
        node_name: "AssignSubtract",
        description: "subtract-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignMultiply,
        surface: "*=",
        legacy_surface: None,
        node_name: "AssignMultiply",
        description: "multiply-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignDivide,
        surface: "/=",
        legacy_surface: None,
        node_name: "AssignDivide",
        description: "divide-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignRemainder,
        surface: "%=",
        legacy_surface: None,
        node_name: "AssignRemainder",
        description: "remainder-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignBitAnd,
        surface: "&=",
        legacy_surface: None,
        node_name: "AssignBitAnd",
        description: "bitwise-and-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
    SyntaxEntry {
        form: NodeForm::AssignBitOr,
        surface: "|=",
        legacy_surface: None,
        node_name: "AssignBitOr",
        description: "bitwise-or-assign",
        migration_hint: None,
        fixity: Fixity::Statement,
        precedence: 0,
    },
];

/// Look up the single table entry for a named semantic node form.
pub fn entry(form: NodeForm) -> &'static SyntaxEntry {
    SYNTAX_TABLE
        .iter()
        .find(|e| e.form == form)
        .expect("every NodeForm must have an entry in SYNTAX_TABLE")
}

/// Canonical ZIL 2.0 surface spelling for a named node form.
pub fn surface(form: NodeForm) -> &'static str {
    entry(form).surface
}

/// Semantic node name (`zil_scope.md §2.5` / `zil_async.md §2`).
pub fn node_name(form: NodeForm) -> &'static str {
    entry(form).node_name
}

/// Semantic description for diagnostics (independent of spelling).
pub fn describe(form: NodeForm) -> &'static str {
    entry(form).description
}

/// Migration hint for a legacy 1.5 spelling, if applicable.
pub fn migration_hint(form: NodeForm) -> Option<&'static str> {
    entry(form).migration_hint
}

/// Format a diagnostic phrase naming a node by semantics and current surface spelling.
pub fn diag_label(form: NodeForm) -> String {
    let e = entry(form);
    format!("{} (`{}`)", e.description, e.surface)
}

/// Map a `BinaryOp` to its `NodeForm`.
pub const fn binary_op_form(op: BinaryOp) -> NodeForm {
    match op {
        BinaryOp::Multiply => NodeForm::Multiply,
        BinaryOp::Divide => NodeForm::Divide,
        BinaryOp::Remainder => NodeForm::Remainder,
        BinaryOp::MultiplyWrapping => NodeForm::MultiplyWrapping,
        BinaryOp::Add => NodeForm::Add,
        BinaryOp::Subtract => NodeForm::Subtract,
        BinaryOp::AddWrapping => NodeForm::AddWrapping,
        BinaryOp::SubtractWrapping => NodeForm::SubtractWrapping,
        BinaryOp::ShiftLeft => NodeForm::ShiftLeft,
        BinaryOp::ShiftRight => NodeForm::ShiftRight,
        BinaryOp::BitAnd => NodeForm::BitAnd,
        BinaryOp::BitOr => NodeForm::BitOr,
        BinaryOp::Range => NodeForm::Range,
        BinaryOp::RangeInclusive => NodeForm::RangeInclusive,
        BinaryOp::Equal => NodeForm::Equal,
        BinaryOp::NotEqual => NodeForm::NotEqual,
        BinaryOp::Less => NodeForm::Less,
        BinaryOp::LessEqual => NodeForm::LessEqual,
        BinaryOp::Greater => NodeForm::Greater,
        BinaryOp::GreaterEqual => NodeForm::GreaterEqual,
        BinaryOp::And => NodeForm::And,
        BinaryOp::Or => NodeForm::Or,
    }
}

/// Map an `AssignOp` to its `NodeForm`.
pub const fn assign_op_form(op: AssignOp) -> NodeForm {
    match op {
        AssignOp::Set => NodeForm::AssignSet,
        AssignOp::Add => NodeForm::AssignAdd,
        AssignOp::Subtract => NodeForm::AssignSubtract,
        AssignOp::Multiply => NodeForm::AssignMultiply,
        AssignOp::Divide => NodeForm::AssignDivide,
        AssignOp::Remainder => NodeForm::AssignRemainder,
        AssignOp::BitAnd => NodeForm::AssignBitAnd,
        AssignOp::BitOr => NodeForm::AssignBitOr,
    }
}

/// Map a `Symbol` to its canonical ZIL 2.0 infix `NodeForm` and precedence.
pub fn infix_form(symbol: Symbol) -> Option<(&'static SyntaxEntry, InfixKind)> {
    let (form, kind) = match symbol {
        Symbol::Pipe => (NodeForm::Pipeline, InfixKind::Pipeline),
        Symbol::BarBar => (NodeForm::Or, InfixKind::Binary(BinaryOp::Or)),
        Symbol::AmpAmp => (NodeForm::And, InfixKind::Binary(BinaryOp::And)),
        Symbol::EqEq => (NodeForm::Equal, InfixKind::Binary(BinaryOp::Equal)),
        Symbol::BangEq => (NodeForm::NotEqual, InfixKind::Binary(BinaryOp::NotEqual)),
        Symbol::Lt => (NodeForm::Less, InfixKind::Binary(BinaryOp::Less)),
        Symbol::LtEq => (NodeForm::LessEqual, InfixKind::Binary(BinaryOp::LessEqual)),
        Symbol::Gt => (NodeForm::Greater, InfixKind::Binary(BinaryOp::Greater)),
        Symbol::GtEq => (
            NodeForm::GreaterEqual,
            InfixKind::Binary(BinaryOp::GreaterEqual),
        ),
        Symbol::QuestionQuestion => (NodeForm::Coalesce, InfixKind::Coalesce),
        Symbol::DotDot => (NodeForm::Range, InfixKind::Binary(BinaryOp::Range)),
        Symbol::DotDotEq => (
            NodeForm::RangeInclusive,
            InfixKind::Binary(BinaryOp::RangeInclusive),
        ),
        Symbol::Bar => (NodeForm::BitOr, InfixKind::Binary(BinaryOp::BitOr)),
        Symbol::BarCaret => (NodeForm::Xor, InfixKind::Xor),
        Symbol::Amp => (NodeForm::BitAnd, InfixKind::Binary(BinaryOp::BitAnd)),
        Symbol::Shl => (NodeForm::ShiftLeft, InfixKind::Binary(BinaryOp::ShiftLeft)),
        Symbol::Shr => (
            NodeForm::ShiftRight,
            InfixKind::Binary(BinaryOp::ShiftRight),
        ),
        Symbol::Plus => (NodeForm::Add, InfixKind::Binary(BinaryOp::Add)),
        Symbol::Minus => (NodeForm::Subtract, InfixKind::Binary(BinaryOp::Subtract)),
        Symbol::PlusWrapping => (
            NodeForm::AddWrapping,
            InfixKind::Binary(BinaryOp::AddWrapping),
        ),
        Symbol::MinusWrapping => (
            NodeForm::SubtractWrapping,
            InfixKind::Binary(BinaryOp::SubtractWrapping),
        ),
        Symbol::Star => (NodeForm::Multiply, InfixKind::Binary(BinaryOp::Multiply)),
        Symbol::Slash => (NodeForm::Divide, InfixKind::Binary(BinaryOp::Divide)),
        Symbol::Percent => (NodeForm::Remainder, InfixKind::Binary(BinaryOp::Remainder)),
        Symbol::StarWrapping => (
            NodeForm::MultiplyWrapping,
            InfixKind::Binary(BinaryOp::MultiplyWrapping),
        ),
        _ => return None,
    };
    Some((entry(form), kind))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfixKind {
    Pipeline,
    Coalesce,
    Xor,
    Binary(BinaryOp),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn syntax_table_has_unique_forms_and_valid_precedences() {
        let mut seen = HashSet::new();
        for e in SYNTAX_TABLE {
            assert!(seen.insert(e.form), "duplicate NodeForm {:?}", e.form);
            assert!(!e.surface.is_empty());
            assert!(!e.node_name.is_empty());
            assert!(!e.description.is_empty());
            match e.fixity {
                Fixity::InfixLeft | Fixity::InfixRight => assert!(e.precedence > 0),
                _ => {}
            }
        }
        // Verify §2.6 precedence: Coalesce (`??`) is lower than Range/Bitwise/Arithmetic
        // and higher than Compare/And/Or.
        assert!(entry(NodeForm::Coalesce).precedence > entry(NodeForm::Equal).precedence);
        assert!(entry(NodeForm::Coalesce).precedence < entry(NodeForm::Range).precedence);
        assert!(entry(NodeForm::Coalesce).precedence < entry(NodeForm::Add).precedence);
        assert_eq!(entry(NodeForm::Coalesce).fixity, Fixity::InfixRight);
    }
}
