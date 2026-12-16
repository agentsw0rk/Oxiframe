//! Lange Strings aus einer JSON-Anfrage herauslösen, bevor `serde_json` sie liest.
//!
//! `serde_json` prüft jedes Byte eines Strings (Escape-Suche, UTF-8): im WASM-Modul etwa 8 Fuel je
//! Zeichen, bei `hash_frames` rund ein Drittel der ganzen Rechnung. Hier wird die Anfrage einmal
//! mit SIMD nach Anführungszeichen abgesucht (unter 1 Fuel je Byte); steht zwischen zwei
//! aufeinanderfolgenden Anführungszeichen ein Stück von mindestens [`MIN_RUN`] Bytes, vor dem
//! `:` steht, wird es in einer kleinen Kopie der Anfrage durch ein Kennzeichen `!k!` ersetzt (`k`
//! = laufende Nummer); die Originalbytes bleiben als Abschnitte der Eingabe erhalten.
//!
//! Das ist nur eine Beschleunigung, keine andere Syntax. Der Aufrufer nimmt das Ergebnis nur,
//! wenn die Kopie fehlerfrei gelesen wird, die Anfrage `hash_frames` ist, jedes Kennzeichen
//! genau einmal im Text und genau einmal als `pixels`-Wert steht ([`count_tokens`],
//! [`token_index`]) und die Pixeltexte sich fehlerfrei dekodieren lassen (Escapes, falsche
//! Zeichen oder Längen fallen so heraus); sonst gilt der gewöhnliche Weg mit der Originalanfrage,
//! auch für alle Fehlermeldungen.

/// Kürzestes Stück zwischen zwei Anführungszeichen, das herausgelöst wird (Bytes).
const MIN_RUN: usize = 256;

/// Die Anfrage ohne die langen Strings und diese selbst.
pub(crate) struct Stripped<'a> {
    pub doc: Vec<u8>,
    /// Die Stücke (ohne Anführungszeichen), `spans[k]` steht in `doc` als `!k!`.
    pub spans: Vec<&'a [u8]>,
}

/// Index `k`, wenn `text` genau `!k!` ist.
pub(crate) fn token_index(text: &str) -> Option<usize> {
    let digits = text.strip_prefix('!')?.strip_suffix('!')?;
    // Nur die Schreibweise von `strip` (keine führenden Nullen).
    if digits.is_empty()
        || digits.len() > 9
        || !digits.bytes().all(|b| b.is_ascii_digit())
        || (digits.len() > 1 && digits.starts_with('0'))
    {
        return None;
    }
    digits.parse().ok()
}

/// Zählt in `doc` jedes Vorkommen von `!k!` (k < `counts.len()`) in `counts[k]`.
pub(crate) fn count_tokens(doc: &[u8], counts: &mut [u32]) {
    let mut i = 0;
    while let Some(off) = doc[i..].iter().position(|&b| b == b'!') {
        let start = i + off + 1;
        let mut end = start;
        while end < doc.len() && doc[end].is_ascii_digit() && end - start < 10 {
            end += 1;
        }
        if end > start && doc.get(end) == Some(&b'!') && (end - start == 1 || doc[start] != b'0') {
            let k = doc[start..end]
                .iter()
                .fold(0usize, |k, &d| k * 10 + usize::from(d - b'0'));
            if k < counts.len() {
                counts[k] += 1;
            }
        }
        // Das schließende `!` kann das öffnende des nächsten Kennzeichens sein.
        i = start;
    }
}

/// Ersetzt alle langen Stücke zwischen Anführungszeichen; `None`, wenn es keins gibt.
pub(crate) fn strip(input: &[u8]) -> Option<Stripped<'_>> {
    let mut doc = Vec::new();
    let mut spans: Vec<&[u8]> = Vec::new();
    let mut last = 0;
    let mut open = find_quote(input, 0)?;
    while let Some(close) = find_quote(input, open + 1) {
        if close - open > MIN_RUN && follows_colon(input, open) {
            doc.extend_from_slice(&input[last..=open]);
            doc.extend_from_slice(format!("!{}!", spans.len()).as_bytes());
            spans.push(&input[open + 1..close]);
            last = close;
        }
        open = close;
    }
    if spans.is_empty() {
        return None;
    }
    doc.extend_from_slice(&input[last..]);
    Some(Stripped { doc, spans })
}

/// Steht vor `input[at]` (nach etwas Leerraum) ein `:`?
fn follows_colon(input: &[u8], at: usize) -> bool {
    input[..at]
        .iter()
        .rev()
        .take(16)
        .find(|b| !b.is_ascii_whitespace())
        == Some(&b':')
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fn find_quote(input: &[u8], from: usize) -> Option<usize> {
    use core::arch::wasm32::*;
    let mut i = from;
    let quote = u8x16_splat(b'"');
    let load = |at: usize| {
        // SAFETY: Aufrufer prüfen `at + 16 <= input.len()`.
        unsafe { u8x16_eq(v128_load(input.as_ptr().add(at) as *const v128), quote) }
    };
    // 64 Bytes je Durchlauf, solange kein Anführungszeichen darin ist.
    while i + 64 <= input.len() {
        let any = v128_or(
            v128_or(load(i), load(i + 16)),
            v128_or(load(i + 32), load(i + 48)),
        );
        if v128_any_true(any) {
            break;
        }
        i += 64;
    }
    while i + 16 <= input.len() {
        let mask = i8x16_bitmask(load(i));
        if mask != 0 {
            return Some(i + mask.trailing_zeros() as usize);
        }
        i += 16;
    }
    input[i..].iter().position(|&b| b == b'"').map(|p| i + p)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
fn find_quote(input: &[u8], from: usize) -> Option<usize> {
    input[from..]
        .iter()
        .position(|&b| b == b'"')
        .map(|p| from + p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_long_strings_after_colon_only() {
        let long = "QUJD".repeat(100);
        let doc = format!(
            r#"{{"a":"short","pixels": "{long}==","b":"{}x","c":"{}","d":["{}"]}}"#,
            "A".repeat(300),
            "A".repeat(100),
            "B".repeat(300)
        );
        let s = strip(doc.as_bytes()).unwrap();
        assert_eq!(s.spans.len(), 2);
        assert_eq!(s.spans[0], format!("{long}==").as_bytes());
        assert_eq!(s.spans[1], format!("{}x", "A".repeat(300)).as_bytes());
        assert_eq!(
            String::from_utf8(s.doc).unwrap(),
            format!(
                r#"{{"a":"short","pixels": "!0!","b":"!1!","c":"{}","d":["{}"]}}"#,
                "A".repeat(100),
                "B".repeat(300)
            )
        );
        assert!(strip(br#"{"a":"b"}"#).is_none());
        assert!(strip(b"no quotes at all").is_none());
        // Kein `:` davor, ein Anführungszeichen mitten im Stück.
        let bad = format!(r#"{{"p":["{}"]}}"#, "A".repeat(300));
        assert!(strip(bad.as_bytes()).is_none());
        let esc = format!(r#"{{"p":"{}\"{}"}}"#, "A".repeat(300), "A".repeat(10));
        let s = strip(esc.as_bytes()).unwrap();
        assert_eq!(s.spans[0].len(), 301);
    }

    #[test]
    fn find_quote_all_positions() {
        for len in [0, 1, 15, 16, 17, 63, 64, 65, 200] {
            for q in 0..len {
                let mut v = vec![b'A'; len];
                v[q] = b'"';
                assert_eq!(find_quote(&v, 0), Some(q));
                assert_eq!(find_quote(&v, q), Some(q));
                assert_eq!(find_quote(&v, q + 1), None);
            }
            assert_eq!(find_quote(&vec![b'A'; len], 0), None);
        }
    }

    #[test]
    fn token_helpers() {
        assert_eq!(token_index("!0!"), Some(0));
        assert_eq!(token_index("!12!"), Some(12));
        assert_eq!(token_index("!012!"), None);
        assert_eq!(token_index("!!"), None);
        assert_eq!(token_index("!1"), None);
        assert_eq!(token_index("x!1!"), None);
        let mut counts = [0; 3];
        count_tokens(
            br#"{"p":"!0!","q":"!1!!2!","r":"!2!x!1!","s":"!7!"}"#,
            &mut counts,
        );
        assert_eq!(counts, [1, 2, 2]);
    }
}
