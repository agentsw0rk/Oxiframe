//! Base64 (RFC 4648, Standardalphabet) für Vektoren in der JSON-Schnittstelle. Klein und ohne
//! Abhängigkeit; `=`-Auffüllung ist erlaubt, aber nicht nötig, Leerzeichen sind nicht erlaubt.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const ERROR: &str = "ungültiges Base64";

pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Wert eines Base64-Zeichens, 0xff für andere Bytes.
const VALUE: [u8; 256] = {
    let mut table = [0xff; 256];
    let mut i = 0;
    while i < 64 {
        table[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    table
};

/// Wert eines Base64-Zeichens (0..64), 0xff für andere Bytes.
pub(crate) fn value(c: u8) -> u8 {
    VALUE[c as usize]
}

/// Dekodiert `text` (ohne `=`) und hängt die Bytes an `out` an. Ein Rest von 2 oder 3 Zeichen
/// ist nur am Ende von `text` erlaubt.
fn decode_into(text: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
    if text.len() % 4 == 1 {
        return Err(ERROR);
    }
    let (full, rest) = text.as_chunks::<4>();
    out.reserve(full.len() * 3 + 2);
    // Tabelle statt Verzweigungen, Fehler gesammelt (im WASM-Modul wenige Befehle je Byte).
    let mut bad = 0u8;
    for group in full {
        let [a, b, c, d] = group.map(|x| VALUE[x as usize]);
        bad |= a | b | c | d;
        let n = u32::from(a) << 18 | u32::from(b) << 12 | u32::from(c) << 6 | u32::from(d);
        out.extend_from_slice(&[(n >> 16) as u8, (n >> 8) as u8, n as u8]);
    }
    if bad & 0xc0 != 0 {
        return Err(ERROR);
    }
    if !rest.is_empty() {
        let mut n = 0u32;
        for (i, &c) in rest.iter().enumerate() {
            let v = VALUE[c as usize];
            if v == 0xff {
                return Err(ERROR);
            }
            n |= u32::from(v) << (18 - 6 * i);
        }
        // Zwei Zeichen ergeben ein Byte, drei Zeichen zwei; überzählige Bits müssen 0 sein.
        let bytes = rest.len() - 1;
        if n & (0xff_ffff >> (8 * bytes)) != 0 {
            return Err(ERROR);
        }
        for i in 0..bytes {
            out.push((n >> (16 - 8 * i)) as u8);
        }
    }
    Ok(())
}

/// Dekodiert `text` und ruft `f` für je `chunk` Bytes auf (für Vektoren: ein Aufruf je Vektor,
/// ohne die ganze Bytefolge zwischenzuspeichern). Fehler, wenn die Länge kein Vielfaches von
/// `chunk` ist. Gibt die Zahl der Aufrufe zurück.
pub fn decode_chunks(
    text: &str,
    chunk: usize,
    mut f: impl FnMut(&[u8]),
) -> Result<usize, &'static str> {
    /// Zeichen je Stück (Vielfaches von 4).
    const PIECE: usize = 4 * 4096;
    if chunk == 0 {
        return Err("Blockgröße 0");
    }
    let text = text.trim_end_matches('=').as_bytes();
    let mut pending = Vec::with_capacity(chunk + PIECE / 4 * 3 + 2);
    let mut calls = 0;
    for piece in text.chunks(PIECE) {
        decode_into(piece, &mut pending)?;
        let mut start = 0;
        while pending.len() - start >= chunk {
            f(&pending[start..start + chunk]);
            start += chunk;
            calls += 1;
        }
        pending.drain(..start);
    }
    if !pending.is_empty() {
        return Err("Länge passt nicht zur Blockgröße");
    }
    Ok(calls)
}

/// Dekodiert `text`, das genau `len` Bytes ergeben muss (Puffer in einem Stück, ohne Wachsen).
pub fn decode_exact(text: &str, len: usize) -> Result<Vec<u8>, &'static str> {
    let text = text.trim_end_matches('=').as_bytes();
    let decoded = text.len() / 4 * 3 + [0, 0, 1, 2][text.len() % 4];
    if text.len() % 4 == 1 || decoded != len {
        return Err("Länge der Pixeldaten passt nicht zu Breite und Höhe");
    }
    let mut out = Vec::with_capacity(len);
    decode_into(text, &mut out)?;
    Ok(out)
}

/// Dekodiert `text` vollständig.
pub fn decode(text: &str) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    decode_into(text.trim_end_matches('=').as_bytes(), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc4648_examples() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (plain, coded) in cases {
            assert_eq!(encode(plain.as_bytes()), coded);
            assert_eq!(decode(coded).unwrap(), plain.as_bytes());
            assert_eq!(
                decode(coded.trim_end_matches('=')).unwrap(),
                plain.as_bytes()
            );
        }
    }

    #[test]
    fn roundtrip_and_errors() {
        let bytes: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
        for n in 0..bytes.len() {
            assert_eq!(decode(&encode(&bytes[..n])).unwrap(), &bytes[..n]);
        }
        assert!(decode("Zg=a").is_err());
        assert!(decode("Z").is_err());
        assert!(decode("Zh==").is_err()); // überzählige Bits
        assert!(decode("Zm9v Yg").is_err());
        assert!(decode("Zm9v\nYg").is_err());
        let mut rows = Vec::new();
        assert_eq!(
            decode_chunks(&encode(b"abcdef"), 2, |c| rows.push(c.to_vec())),
            Ok(3)
        );
        assert_eq!(rows, [b"ab", b"cd", b"ef"]);
        assert!(decode_chunks(&encode(b"abcde"), 2, |_| ()).is_err());
        // Über mehrere Stücke hinweg, Blockgröße kein Teiler der Stückgröße.
        let long: Vec<u8> = (0..100_000u32).map(|i| (i * 7919 % 251) as u8).collect();
        let mut back = Vec::new();
        assert_eq!(
            decode_chunks(&encode(&long), 40, |c| back.extend_from_slice(c)),
            Ok(2500)
        );
        assert_eq!(back, long);
        assert!(decode_chunks(&encode(&long), 3072, |_| ()).is_err());
    }
}
