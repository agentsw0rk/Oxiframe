//! Versuchscrate der Machbarkeitsstudie `docs/plan-video-embeddings.md` (Stufe B): der Videozweig von
//! X-CLIP B/32 (`microsoft/xclip-base-patch32`, MIT) in candle, f32, nur CPU, ohne Python. Zum Abgleich
//! mit dem veröffentlichten Testvektor der Transformers gehören auch der Textzweig und der Prompt-Generator.
//!
//! Dieses Crate wird von der CLI nicht benutzt; es ändert das Verhalten von `oxiframe` nicht.

pub mod model;
pub mod preprocess;
pub mod quant;
pub mod reference;
pub mod segment;

pub use model::{Config, Parts, XClip};
