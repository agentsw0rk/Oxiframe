//! oxiframe-Kern als WASM-Tool nach der ahornblatt Tool-ABI v1 (ADR-0029): Core-Modul für
//! `wasm32-unknown-unknown` ohne Imports, Exporte `memory`, `gw_alloc(len) -> ptr` und
//! `gw_call(ptr, len) -> (ptr << 32) | len`. Eingabe: Argumente als UTF-8-JSON; Ausgabe: JSON
//! `{"ok": "<Antwort als JSON-Text>"}` oder `{"err": "<Fehlermeldung>"}`.
//!
//! Die Klebeschicht folgt der von `ahornblatt-toolbuild` erzeugten (`ABI_GLUE`); die Anfragen
//! verarbeitet [`oxiframe_core::api::run`]. Jeder Aufruf läuft in einer frischen Instanz, Speicher
//! wird daher nicht freigegeben. Siehe `docs/wasm-kern.md`.

use serde_json::json;

/// Verarbeitet eine Anfrage und liefert die Antwort im Format von `gw_call`
/// (`{"ok": …}` oder `{"err": …}`). Nativ für Tests nutzbar.
pub fn call(input: &[u8]) -> String {
    let output = match oxiframe_core::api::run(input) {
        Ok(text) => json!({ "ok": text }),
        Err(error) => json!({ "err": error }),
    };
    output.to_string()
}

/// Reserviert `len` Bytes für die Eingabe.
#[unsafe(no_mangle)]
pub extern "C" fn gw_alloc(len: i32) -> i32 {
    let mut buffer = Vec::<u8>::with_capacity(len.max(0) as usize);
    let pointer = buffer.as_mut_ptr();
    std::mem::forget(buffer);
    pointer as i32
}

/// Führt die Anfrage aus; liefert `(ptr << 32) | len` eines JSON `{"ok": …}` oder `{"err": …}`.
#[unsafe(no_mangle)]
pub extern "C" fn gw_call(pointer: i32, len: i32) -> i64 {
    let len = len.max(0) as usize;
    let input: &[u8] = if len == 0 {
        &[]
    } else {
        // SAFETY: `pointer`/`len` stammen aus `gw_alloc` und wurden vom Host gefüllt. Der
        // Puffer wird nur gelesen und nicht freigegeben (jeder Aufruf hat eine frische Instanz).
        unsafe { std::slice::from_raw_parts(pointer as *const u8, len) }
    };
    let bytes = call(input).into_bytes().into_boxed_slice();
    let len = bytes.len() as i64;
    let pointer = Box::into_raw(bytes) as *mut u8 as i64;
    (pointer << 32) | len
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn ok(input: &str) -> Value {
        let out: Value = serde_json::from_str(&call(input.as_bytes())).unwrap();
        let text = out["ok"]
            .as_str()
            .unwrap_or_else(|| panic!("kein ok: {out}"));
        serde_json::from_str(text).unwrap()
    }

    fn err(input: &str) -> String {
        let out: Value = serde_json::from_str(&call(input.as_bytes())).unwrap();
        out["err"]
            .as_str()
            .unwrap_or_else(|| panic!("kein err: {out}"))
            .to_owned()
    }

    #[test]
    fn info_and_envelope() {
        assert_eq!(ok(r#"{"op":"info"}"#)["ops"][0], "compare");
        assert_eq!(
            ok(r#"{"args":{"op":"info"},"config":{"x":1}}"#)["name"],
            "oxiframe-core"
        );
    }

    #[test]
    fn hash_frames_wiring() {
        let pixels = oxiframe_core::base64::encode(&[7u8; 8 * 8 * 3]);
        let request = format!(r#"{{"op":"hash_frames","width":8,"height":8,"pixels":"{pixels}"}}"#);
        let native = oxiframe_core::api::run(request.as_bytes()).unwrap();
        let out: Value = serde_json::from_str(&call(request.as_bytes())).unwrap();
        assert_eq!(out["ok"].as_str(), Some(native.as_str()));
        assert!(
            err(r#"{"op":"hash_frames","width":8,"height":8,"pixels":"AAAA"}"#).contains("Länge")
        );
    }

    #[test]
    fn errors_are_json_not_panics() {
        for bad in [
            "",
            "kein json",
            "[]",
            "{}",
            r#"{"op":"gibt es nicht"}"#,
            r#"{"op":"compare"}"#,
            r#"{"op":"compare","query":["zz"],"target":[]}"#,
            r#"{"op":"compare","query":[],"target":[],"tippfehler":1}"#,
            r#"{"op":"align","pairs":[[0,1]]}"#,
            r#"{"op":"compare_embeddings","query":{"data":"!!","dim":2},"target":{"vectors":[[1,0]]}}"#,
            r#"{"op":"compare_embeddings","query":{"vectors":[[1,0]]},"target":{"vectors":[[1,0,0]]}}"#,
            r#"{"op":"compare","query":[],"target":[],"method":"schnell"}"#,
            r#"{"op":"merge_similar","frames":[]}"#,
            r#"{"op":"align","query":[],"target":[],"offset_tolerance":0}"#,
        ] {
            assert!(!err(bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn compare_with_hex_lists() {
        let a = "0f".repeat(32);
        let b = "f0".repeat(32);
        let r = ok(&format!(
            r#"{{"op":"compare","query":["{a}"],"target":["{a}","{b}"]}}"#
        ));
        assert_eq!(r["query_in_target"], 1.0);
        assert_eq!(r["target_in_query"], 0.5);
        assert!(r.get("segments").is_none());
        let r = ok(r#"{"op":"compare","query":[],"target":[]}"#);
        assert!(r["query_in_target"].is_null());
    }
}
