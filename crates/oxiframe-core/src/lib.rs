//! Reiner Kern von oxiframe: Hash-Vergleich, Zusammenfassen gleicher Frames, Alignment,
//! MIH-Index im Speicher und Embedding-Vergleich auf fertigen Hashes bzw. Vektoren.
//!
//! Ohne Dateien, Prozesse, mmap und Modell (das Feature `mmap` ergänzt `Index::save`/`Index::load`
//! für die CLI). Baut für `wasm32-unknown-unknown`; das WASM-Tool liegt in `oxiframe-wasm`,
//! die JSON-Schnittstelle dafür in [`api`]. Siehe `docs/wasm-kern.md`.

pub mod align;
pub mod api;
pub mod base64;
pub mod dup;
pub mod embed;
pub mod hash;
pub mod index;
pub mod matching;
pub mod pdq;
mod pdq_dct;
mod pdq_fast;
mod strip;
