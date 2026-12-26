//! Inhaltsbasiertes Video-Fingerprinting (Arbeitstitel). Konzept: siehe `Work.md`.
//!
//! Die reinen Teile (Hash-Typen, Matching, Alignment, Index, Embedding-Vergleich) liegen im Crate
//! `oxiframe-core` (auch für WASM, siehe `docs/wasm-kern.md`) und werden hier unter den alten
//! Pfaden re-exportiert.

pub use oxiframe_core::{align, dup, index, matching};

pub mod embed;
pub mod embindex;
pub mod eval;
pub mod hash;
pub mod ingest;
