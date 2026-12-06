#![forbid(unsafe_code)]

//! ZIL verified body IR and wire codec.
//!
//! `body` is the active typed IR, CFG, certificate, and binary wire format
//! shared by `zil-typeck`, `zil-semantics`, `zil-solve`, `zil-check`,
//! `zil-interp`, and `zil-backend-llvm`.

pub mod body;
pub mod ct_artifact;
