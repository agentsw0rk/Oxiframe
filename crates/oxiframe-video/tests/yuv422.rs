//! `YuvToRgb` für 4:2:2 (und zur Kontrolle 4:2:0) muss `ffmpeg -cpuflags 0 ... scale=lanczos,
//! format=rgb24` (swscale, reiner C-Pfad) Byte für Byte treffen: alle fünf Farbmatrizen, begrenzter
//! und voller Bereich, zufällige Werte inklusive Extremen. Ohne `ffmpeg` übersprungen.

use std::path::PathBuf;
use std::process::Command;

use oxiframe_video::yuv::{ColorMatrix, Subsampling, YuvToRgb};

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Prüfmuster: Zufall (LCG) mit eingestreuten Extremwerten 0, 16, 235, 240 und 255.
fn pattern(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    let mut v: Vec<u8> = (0..len)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            (state >> 24) as u8
        })
        .collect();
    for (i, e) in [0u8, 255, 16, 235, 240, 128, 1, 254].iter().enumerate() {
        let at = (i * 37 + 3) % len;
        v[at] = *e;
    }
    v
}

#[test]
fn rgb_conversion_equals_swscale() {
    if !Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        eprintln!("ffmpeg fehlt: Test übersprungen");
        return;
    }
    let dir = TempDir(std::env::temp_dir().join(format!("oxiframe-yuv422-{}", std::process::id())));
    std::fs::create_dir_all(&dir.0).unwrap();
    let (w, h) = (64usize, 36usize);
    let cases = [
        (ColorMatrix::Bt709, "bt709"),
        (ColorMatrix::Bt601, "smpte170m"),
        (ColorMatrix::Bt601, "bt470bg"),
        (ColorMatrix::Fcc, "fcc"),
        (ColorMatrix::Smpte240m, "smpte240m"),
        (ColorMatrix::Bt2020Nc, "bt2020nc"),
    ];
    for (subsampling, pix_fmt) in [
        (Subsampling::Yuv422, "yuv422p"),
        (Subsampling::Yuv420, "yuv420p"),
    ] {
        let ch = if subsampling == Subsampling::Yuv422 {
            h
        } else {
            h / 2
        };
        let (y, u, v) = (
            pattern(w * h, 1),
            pattern(w / 2 * ch, 2),
            pattern(w / 2 * ch, 3),
        );
        let input = dir.0.join(format!("{pix_fmt}.yuv"));
        std::fs::write(&input, [&y[..], &u[..], &v[..]].concat()).unwrap();
        for (matrix, name) in cases {
            for (full, range) in [(false, "tv"), (true, "pc")] {
                let out = dir.0.join("out.rgb");
                let status = Command::new("ffmpeg")
                    .args(["-v", "error", "-nostdin", "-y", "-cpuflags", "0"])
                    .args(["-f", "rawvideo", "-pix_fmt", pix_fmt])
                    .args(["-s", &format!("{w}x{h}"), "-i"])
                    .arg(&input)
                    .args([
                        "-vf",
                        &format!(
                            "setparams=colorspace={name}:range={range},\
                             scale={w}:{h}:flags=lanczos,format=rgb24"
                        ),
                        "-f",
                        "rawvideo",
                    ])
                    .arg(&out)
                    .status()
                    .unwrap();
                assert!(status.success());
                let expected = std::fs::read(&out).unwrap();
                let mut rgb = vec![0u8; w * h * 3];
                YuvToRgb::new(matrix, full)
                    .convert_planar(subsampling, w, h, &y, &u, &v, &mut rgb)
                    .unwrap();
                assert_eq!(rgb, expected, "{pix_fmt} {name} {range}");
            }
        }
    }
}

#[test]
fn rows_use_their_own_chroma_row_in_422() {
    // 2x4: je Zeile ein anderes Chroma-Paar; Zeile r muss mit U[r], V[r] gerechnet werden.
    let conv = YuvToRgb::new(ColorMatrix::Bt709, false);
    let luma = [100u8, 110, 120, 130, 140, 150, 160, 170];
    let (u, v) = ([90u8, 128, 128, 200], [128u8, 128, 60, 128]);
    let mut all = [0u8; 24];
    conv.convert_422(2, 4, &luma, &u, &v, &mut all).unwrap();
    for r in 0..4 {
        // 2x2-Bild aus zweimal derselben Zeile r und dem Chroma-Paar r (4:2:0: ein Paar je 2x2).
        let l = [luma[2 * r], luma[2 * r + 1], luma[2 * r], luma[2 * r + 1]];
        let mut one = [0u8; 12];
        conv.convert(2, 2, &l, &u[r..=r], &v[r..=r], &mut one)
            .unwrap();
        assert_eq!(all[6 * r..6 * r + 6], one[..6], "Zeile {r}");
    }
}
