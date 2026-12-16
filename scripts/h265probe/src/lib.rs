//! Messmodul für Etappe 5 Stufe A: liest einen HEVC-Annex-B-Strom über `host.len`/`host.read_at` (wie
//! `oxiframe-video-wasm`), dekodiert ihn mit `rust_h265` in Anzeigereihenfolge und meldet Bildzahl, Größe,
//! Bytezahl und die POSIX-`cksum`-Prüfsumme über alle Bildbytes (Y, U, V je Bild; 16 Bit little endian ab 10 Bit),
//! damit der Lauf mit `ffmpeg ... -f rawvideo - | cksum` verglichen werden kann.
//!
//! Tool-ABI wie das Videomodul: Exporte `memory`, `gw_alloc`, `gw_call`. Anfrage: Text `max=<Bilder>` (0 = alle).
//! Antwort: Text (kein JSON), nur zum Messen.

use rust_h265::{Decoder, Frame, PixelData, parse_annex_b};

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    #[link_name = "read_at"]
    fn host_read_at(offset: i64, ptr: i32, len: i32) -> i32;
    #[link_name = "len"]
    fn host_len() -> i64;
}

#[unsafe(no_mangle)]
pub extern "C" fn gw_alloc(len: i32) -> i32 {
    let mut v: Vec<u8> = Vec::with_capacity(len.max(1) as usize);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p as i32
}

/// POSIX `cksum`: CRC mit Polynom 0x04C11DB7, MSB zuerst, danach die Länge (niederwertiges Byte zuerst), Komplement.
struct Cksum {
    crc: u32,
    len: u64,
    table: [u32; 256],
}

impl Cksum {
    fn new() -> Self {
        let mut table = [0u32; 256];
        for (i, t) in table.iter_mut().enumerate() {
            let mut c = (i as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 {
                    (c << 1) ^ 0x04C1_1DB7
                } else {
                    c << 1
                };
            }
            *t = c;
        }
        Self {
            crc: 0,
            len: 0,
            table,
        }
    }
    fn byte(&mut self, b: u8) {
        self.crc = (self.crc << 8) ^ self.table[((self.crc >> 24) as u8 ^ b) as usize];
    }
    fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.byte(b);
        }
        self.len += data.len() as u64;
    }
    fn finish(mut self) -> (u32, u64) {
        let mut n = self.len;
        while n != 0 {
            self.byte((n & 0xff) as u8);
            n >>= 8;
        }
        (!self.crc, self.len)
    }
}

fn feed(ck: &mut Cksum, f: &Frame) {
    for p in [&f.y, &f.u, &f.v] {
        match p {
            PixelData::U8(v) => ck.update(v),
            PixelData::U16(v) => {
                let bytes: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
                ck.update(&bytes);
            }
        }
    }
}

fn read_all() -> Result<Vec<u8>, String> {
    // SAFETY: Importe ohne Zeiger; der Host liefert nur die Länge.
    let len = unsafe { host_len() }.max(0) as usize;
    let mut data = vec![0u8; len];
    let mut done = 0;
    while done < len {
        let chunk = (len - done).min(1 << 24);
        // SAFETY: `data[done..done+chunk]` ist gültiger, beschreibbarer Speicher dieses Moduls.
        let n = unsafe {
            host_read_at(
                done as i64,
                data.as_mut_ptr().add(done) as i32,
                chunk as i32,
            )
        };
        if n <= 0 {
            return Err(format!("read_at {n} bei {done}"));
        }
        done += n as usize;
    }
    Ok(data)
}

fn run(max: usize) -> Result<String, String> {
    let data = read_all()?;
    let mut dec = Decoder::new().with_display_order();
    let mut ck = Cksum::new();
    let (mut frames, mut w, mut h, mut depth) = (0usize, 0, 0, 0);
    for nal in parse_annex_b(&data) {
        dec.decode_nal(&nal).map_err(|e| format!("{e:?}"))?;
        while let Some(f) = dec.next_output() {
            (w, h, depth) = (f.width, f.height, f.bit_depth);
            feed(&mut ck, &f);
            frames += 1;
        }
        if max > 0 && frames >= max {
            break;
        }
    }
    if max == 0 || frames < max {
        while let Some(f) = dec.flush() {
            (w, h, depth) = (f.width, f.height, f.bit_depth);
            feed(&mut ck, &f);
            frames += 1;
        }
    }
    let (crc, len) = ck.finish();
    Ok(format!(
        "frames={frames} size={w}x{h} depth={depth} input_bytes={} cksum={crc} {len}",
        data.len()
    ))
}

#[unsafe(no_mangle)]
pub extern "C" fn gw_call(ptr: i32, len: i32) -> i64 {
    // SAFETY: `ptr`/`len` stammen von `gw_alloc` und wurden vom Host beschrieben.
    let req = unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) };
    let max = std::str::from_utf8(req)
        .ok()
        .and_then(|s| s.strip_prefix("max="))
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let text = match run(max) {
        Ok(t) => format!("{{\"ok\":\"{t}\"}}"),
        Err(e) => format!("{{\"err\":\"{}\"}}", e.replace('"', "'")),
    };
    let b = text.into_bytes().into_boxed_slice();
    let p = b.as_ptr() as usize;
    let l = b.len();
    std::mem::forget(b);
    ((p as i64) << 32) | l as i64
}
