//! PDQ-Hash (256 Bit) und gehashter Frame. Das Hashen selbst (Dekodieren, PDQ) liegt in
//! `oxiframe::hash`; hier stehen nur die Typen und die Distanz.

use std::fmt::Write;

use serde::{Deserialize, Serialize};

/// PDQ-Hash, 256 Bit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub struct PdqHash(pub [u8; 32]);

impl From<PdqHash> for String {
    fn from(hash: PdqHash) -> Self {
        hash.to_hex()
    }
}

impl TryFrom<String> for PdqHash {
    type Error = &'static str;

    fn try_from(hex: String) -> Result<Self, Self::Error> {
        Self::from_hex(&hex)
    }
}

impl PdqHash {
    /// Hamming-Distanz (0..=256). Gerechnet in vier 64-Bit-Wörtern (dasselbe Ergebnis wie
    /// byteweise, aber deutlich weniger Befehle, vor allem im WASM-Modul).
    pub fn distance(&self, other: &Self) -> u32 {
        self.0
            .as_chunks::<8>()
            .0
            .iter()
            .zip(other.0.as_chunks::<8>().0)
            .map(|(a, b)| (u64::from_ne_bytes(*a) ^ u64::from_ne_bytes(*b)).count_ones())
            .sum()
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().fold(String::with_capacity(64), |mut s, b| {
            // Schreiben in einen String kann nicht fehlschlagen.
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    /// Liest 64 Hex-Zeichen (Groß- oder Kleinschreibung).
    pub fn from_hex(hex: &str) -> Result<Self, &'static str> {
        const ERROR: &str = "PDQ-Hash muss aus 64 Hex-Zeichen bestehen";
        let hex = hex.as_bytes();
        if hex.len() != 64 {
            return Err(ERROR);
        }
        // Tabelle statt Verzweigungen: im WASM-Modul ein Teil der Einlesekosten großer Listen.
        let mut bytes = [0; 32];
        let mut bad = 0;
        for (byte, pair) in bytes.iter_mut().zip(hex.as_chunks::<2>().0) {
            let (high, low) = (HEX_VALUE[pair[0] as usize], HEX_VALUE[pair[1] as usize]);
            bad |= high | low;
            *byte = high << 4 | low;
        }
        if bad & 0xf0 != 0 {
            return Err(ERROR);
        }
        Ok(Self(bytes))
    }
}

/// Wert eines Hex-Zeichens, 0xff für andere Bytes.
const HEX_VALUE: [u8; 256] = {
    let mut table = [0xff; 256];
    let mut i = 0;
    while i < 10 {
        table[b'0' as usize + i] = i as u8;
        i += 1;
    }
    let mut i = 0;
    while i < 6 {
        table[b'a' as usize + i] = 10 + i as u8;
        table[b'A' as usize + i] = 10 + i as u8;
        i += 1;
    }
    table
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameHash {
    pub frame: u64,
    pub seconds: f64,
    /// PDQ-Qualität 0..=100 (Skala wie bei Meta).
    pub quality: u8,
    pub hash: PdqHash,
    /// Anzahl aufeinanderfolgender gehashter Frames, die hier zusammengefasst sind (siehe
    /// [`crate::matching::merge_similar`]). Einzelne Frames haben 1.
    #[serde(default = "one")]
    pub run: u32,
}

fn one() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_and_hex() {
        let zero = PdqHash([0; 32]);
        let ones = PdqHash([0xff; 32]);
        assert_eq!(zero.distance(&ones), 256);
        assert_eq!(ones.to_hex(), "f".repeat(64));
        assert_eq!(PdqHash::try_from(ones.to_hex()), Ok(ones));
        assert!(PdqHash::try_from("ff".to_owned()).is_err());
    }

    /// Die Distanz in 64-Bit-Wörtern stimmt mit der byteweisen überein; Hex in beide Richtungen.
    #[test]
    fn word_distance_matches_bytewise_and_hex_roundtrips() {
        let mut state = 7u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as u8
        };
        for _ in 0..2000 {
            let (mut a, mut b) = ([0u8; 32], [0u8; 32]);
            a.iter_mut().chain(b.iter_mut()).for_each(|x| *x = next());
            let (a, b) = (PdqHash(a), PdqHash(b));
            let bytewise: u32 =
                a.0.iter()
                    .zip(&b.0)
                    .map(|(x, y)| (x ^ y).count_ones())
                    .sum();
            assert_eq!(a.distance(&b), bytewise);
            assert_eq!(PdqHash::from_hex(&a.to_hex()), Ok(a));
            assert_eq!(PdqHash::from_hex(&a.to_hex().to_uppercase()), Ok(a));
        }
        assert!(PdqHash::from_hex(&"g".repeat(64)).is_err());
        assert!(PdqHash::from_hex(&"ä".repeat(32)).is_err());
        assert!(PdqHash::from_hex(&"+f".repeat(32)).is_err());
    }
}
