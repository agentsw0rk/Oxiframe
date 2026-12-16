//! oxiframe-Videokette als WASM-Modul (`wasm32-unknown-unknown`) nach der ahornblatt Tool-ABI v1:
//! Exporte `memory`, `gw_alloc(len) -> ptr`, `gw_call(ptr, len) -> (ptr << 32) | len`, Antwort
//! `{"ok": "<Text>"}` oder `{"err": "<Fehler>"}` (siehe `docs/wasm-kern.md`, Abschnitt 2).
//!
//! Zusätzlich (Feature `host-read`, Standard) zwei Importe aus dem Modul `host`, über die das Modul
//! die Videodatei stückweise liest, statt sie ganz im Speicher zu halten:
//!
//! - `host.len() -> i64`: Länge der Datei in Bytes (während des Aufrufs fest).
//! - `host.read_at(offset: i64, ptr: i32, len: i32) -> i32`: kopiert höchstens `len` Bytes ab
//!   `offset` der Datei in den Speicher des Moduls ab `ptr`. Rückgabe: Zahl der Bytes (weniger nur
//!   am Dateiende, 0 = `offset` am/hinter dem Ende), negativ = Fehler.
//!
//! Vertrag und Messwerte: `docs/wasm-video.md`. Ohne `host-read` ist das Modul importfrei und kann
//! nur `hash_video_bytes` (ganze Datei als Base64 in der Anfrage).

use serde_json::json;

#[cfg(all(feature = "host-read", target_arch = "wasm32"))]
mod host {
    use oxiframe_video::ByteSource;

    #[link(wasm_import_module = "host")]
    unsafe extern "C" {
        #[link_name = "read_at"]
        fn host_read_at(offset: i64, ptr: i32, len: i32) -> i32;
        #[link_name = "len"]
        fn host_len() -> i64;
    }

    /// Datei beim Host.
    pub struct HostSource {
        len: u64,
    }

    impl HostSource {
        pub fn new() -> Self {
            // SAFETY: Import ohne Argumente, der Host liefert nur eine Zahl.
            let len = unsafe { host_len() };
            Self {
                len: len.max(0) as u64,
            }
        }
    }

    impl ByteSource for HostSource {
        fn len(&self) -> u64 {
            self.len
        }

        fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
            // Höchstens 1 GiB je Aufruf (i32), der Rest im nächsten Aufruf.
            let len = buf.len().min(1 << 30);
            let offset = i64::try_from(offset).map_err(|_| "Offset zu groß".to_owned())?;
            // SAFETY: `buf` ist gültiger, beschreibbarer Speicher dieses Moduls mit mindestens `len`
            // Bytes; der Host schreibt laut Vertrag höchstens `len` Bytes ab `ptr`.
            let n = unsafe { host_read_at(offset, buf.as_mut_ptr() as i32, len as i32) };
            if n < 0 {
                return Err(format!("host.read_at meldet Fehler {n}"));
            }
            Ok((n as usize).min(len))
        }
    }
}

/// Verarbeitet eine Anfrage (Format `oxiframe_video::api::run`) und liefert die Antwort im Format
/// von `gw_call`. Nativ (Tests) ohne Leseschnittstelle des Hosts.
pub fn call(input: &[u8]) -> String {
    #[cfg(all(feature = "host-read", target_arch = "wasm32"))]
    let result = {
        let source = host::HostSource::new();
        oxiframe_video::api::run(input, Some(&source))
    };
    #[cfg(not(all(feature = "host-read", target_arch = "wasm32")))]
    let result = oxiframe_video::api::run(input, None);
    match result {
        Ok(text) => json!({ "ok": text }),
        Err(error) => json!({ "err": error }),
    }
    .to_string()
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

    fn reply(input: &str) -> Value {
        serde_json::from_str(&call(input.as_bytes())).unwrap()
    }

    #[test]
    fn info_and_errors() {
        let out = reply(r#"{"op":"info"}"#);
        let info: Value = serde_json::from_str(out["ok"].as_str().unwrap()).unwrap();
        assert_eq!(info["name"], "oxiframe-video");
        for bad in [
            "",
            "[]",
            r#"{"op":"x"}"#,
            r#"{"op":"hash_video"}"#,
            r#"{"op":"hash_video_bytes"}"#,
            r#"{"op":"hash_video_bytes","data":"!!"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA","mode":"fast"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA","tippfehler":1}"#,
            r#"{"op":"index"}"#,
            r#"{"op":"index","mode":"skip"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA","index":"!!"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA","index":"AAAA"}"#,
            r#"{"op":"hash_video_bytes","data":"AAAA","index":5}"#,
        ] {
            assert!(reply(bad)["err"].is_string(), "{bad}");
        }
    }
}
