//! PDQ-Hash und Qualität eines RGB24-Frames (Hashen aus Pixeln, ohne Dekodieren).
//!
//! Das Ergebnis ist bitgleich zu dem, was die CLI (`oxiframe hash`) für jeden Frame macht:
//! `pdqhash::generate_pdq_full_size` auf dem Frame in seiner Größe (ohne weiteres Skalieren;
//! `ffmpeg` skaliert vorher) und Qualität `(q * 100) as u8`. Gerechnet wird mit dem eigenen,
//! schnelleren Port in `pdq_fast` (WASM-SIMD im Modul, sonst skalar), dessen Bitgleichheit zu
//! `pdqhash` die Tests und `docs/wasm-kern.md` (Abschnitt 9) belegen. Importfrei auf
//! `wasm32-unknown-unknown`.

pub use crate::pdq_fast::{MIN_DIM, hash_base64, hash_rgb24};
