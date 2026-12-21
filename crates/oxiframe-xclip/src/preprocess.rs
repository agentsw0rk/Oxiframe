//! Vorverarbeitung wie der Transformers-Prozessor von X-CLIP (`VideoMAEImageProcessor`): Verkleinern der
//! kurzen Seite mit PIL-Bilinear, Zuschnitt in der Mitte, Skalieren auf 0 bis 1, ImageNet-Normierung.
//! Dazu der Kurzweg für Bilder, die die Videokette schon auf 224×224 gestaucht hat (Stufe-B-Messung).

use anyhow::{Result, ensure};

/// Bits der Festkomma-Koeffizienten (PIL: `PRECISION_BITS = 32 - 8 - 2`).
const PRECISION_BITS: u32 = 22;

/// Zielgröße beim Verkleinern der kurzen Seite auf `short` (Transformers `get_resize_output_image_size`
/// mit `default_to_square = false`): die lange Seite wird abgeschnitten (`int`), nicht gerundet.
pub fn short_side_size(width: usize, height: usize, short: usize) -> (usize, usize) {
    if width == height {
        return (short, short);
    }
    let (s, l) = if width < height {
        (width, height)
    } else {
        (height, width)
    };
    let long = (short as f64 * l as f64 / s as f64) as usize;
    if width < height {
        (short, long)
    } else {
        (long, short)
    }
}

struct Coeffs {
    /// Je Ausgabeposition: erste Eingabeposition und Anzahl.
    bounds: Vec<(usize, usize)>,
    ksize: usize,
    k: Vec<i64>,
}

/// Koeffizienten von PIL (`precompute_coeffs`, Filter BILINEAR, 8 Bit) für eine Achse.
fn coeffs(in_size: usize, out_size: usize) -> Coeffs {
    let scale = in_size as f64 / out_size as f64;
    let filterscale = scale.max(1.0);
    let support = filterscale;
    let ksize = support.ceil() as usize * 2 + 1;
    let ss = 1.0 / filterscale;
    let mut bounds = Vec::with_capacity(out_size);
    let mut k = vec![0i64; out_size * ksize];
    for xx in 0..out_size {
        let center = (xx as f64 + 0.5) * scale;
        let xmin = ((center - support + 0.5) as isize).max(0) as usize;
        let xmax = (((center + support + 0.5) as isize).max(0) as usize).min(in_size);
        let n = xmax.saturating_sub(xmin);
        let mut w: Vec<f64> = (0..n)
            .map(|x| {
                let d = ((x + xmin) as f64 - center + 0.5) * ss;
                let d = d.abs();
                if d < 1.0 { 1.0 - d } else { 0.0 }
            })
            .collect();
        let sum: f64 = w.iter().sum();
        if sum != 0.0 {
            for v in &mut w {
                *v /= sum;
            }
        }
        let one = f64::from(1u32 << PRECISION_BITS);
        for (x, v) in w.iter().enumerate() {
            let scaled = v * one;
            k[xx * ksize + x] = if scaled < 0.0 {
                (-0.5 + scaled) as i64
            } else {
                (0.5 + scaled) as i64
            };
        }
        bounds.push((xmin, n));
    }
    Coeffs { bounds, ksize, k }
}

fn clip8(v: i64) -> u8 {
    (v >> PRECISION_BITS).clamp(0, 255) as u8
}

/// Verkleinert (oder vergrößert) ein RGB-Bild (Zeilen zuerst, 3 Byte je Pixel) wie `PIL.Image.resize` mit
/// `Image.BILINEAR`: erst waagerecht, dann senkrecht, je Durchgang auf 8 Bit gerundet.
pub fn pil_resize_bilinear(
    src: &[u8],
    (sw, sh): (usize, usize),
    (dw, dh): (usize, usize),
) -> Result<Vec<u8>> {
    ensure!(src.len() == sw * sh * 3, "Bildgröße passt nicht zum Puffer");
    ensure!(
        sw > 0 && sh > 0 && dw > 0 && dh > 0,
        "Bildgröße darf nicht 0 sein"
    );
    let half = 1i64 << (PRECISION_BITS - 1);
    // Waagerecht: sh Zeilen, dw Spalten.
    let mut tmp = if dw == sw {
        src.to_vec()
    } else {
        let c = coeffs(sw, dw);
        let mut out = vec![0u8; sh * dw * 3];
        for y in 0..sh {
            let row = &src[y * sw * 3..(y + 1) * sw * 3];
            for (x, &(xmin, n)) in c.bounds.iter().enumerate() {
                let k = &c.k[x * c.ksize..x * c.ksize + n];
                for ch in 0..3 {
                    let mut acc = half;
                    for (j, &kj) in k.iter().enumerate() {
                        acc += i64::from(row[(xmin + j) * 3 + ch]) * kj;
                    }
                    out[(y * dw + x) * 3 + ch] = clip8(acc);
                }
            }
        }
        out
    };
    if dh != sh {
        let c = coeffs(sh, dh);
        let mut out = vec![0u8; dh * dw * 3];
        for (y, &(ymin, n)) in c.bounds.iter().enumerate() {
            let k = &c.k[y * c.ksize..y * c.ksize + n];
            for x in 0..dw * 3 {
                let mut acc = half;
                for (j, &kj) in k.iter().enumerate() {
                    acc += i64::from(tmp[(ymin + j) * dw * 3 + x]) * kj;
                }
                out[y * dw * 3 + x] = clip8(acc);
            }
        }
        tmp = out;
    }
    Ok(tmp)
}

/// Schneidet `crop`×`crop` aus der Mitte (Transformers `center_crop`: `(Rest) // 2`).
pub fn center_crop(
    src: &[u8],
    (w, h): (usize, usize),
    (cw, ch): (usize, usize),
) -> Result<Vec<u8>> {
    ensure!(src.len() == w * h * 3, "Bildgröße passt nicht zum Puffer");
    ensure!(cw <= w && ch <= h, "Zuschnitt größer als das Bild");
    let (left, top) = ((w - cw) / 2, (h - ch) / 2);
    let mut out = Vec::with_capacity(cw * ch * 3);
    for y in top..top + ch {
        out.extend_from_slice(&src[(y * w + left) * 3..(y * w + left + cw) * 3]);
    }
    Ok(out)
}

/// Werte aus `preprocessor_config.json` (Mittelwert und Streuung je Kanal, Größe).
#[derive(Debug, Clone, PartialEq)]
pub struct Normalise {
    pub mean: [f32; 3],
    pub std: [f32; 3],
    /// Kurze Seite beim Verkleinern und Kantenlänge des Zuschnitts.
    pub size: usize,
}

impl Default for Normalise {
    /// Werte von `microsoft/xclip-base-patch32` (`preprocessor_config.json`).
    fn default() -> Self {
        Self {
            mean: [0.485, 0.456, 0.406],
            std: [0.229, 0.224, 0.225],
            size: 224,
        }
    }
}

impl Normalise {
    /// Liest `preprocessor_config.json`.
    pub fn from_json(text: &str) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_str(text)?;
        let triple = |key: &str| -> Result<[f32; 3]> {
            let a = v[key]
                .as_array()
                .filter(|a| a.len() == 3)
                .ok_or_else(|| anyhow::anyhow!("{key} fehlt oder hat nicht 3 Werte"))?;
            let mut out = [0f32; 3];
            for (o, x) in out.iter_mut().zip(a) {
                *o = x
                    .as_f64()
                    .ok_or_else(|| anyhow::anyhow!("{key}: keine Zahl"))?
                    as f32;
            }
            Ok(out)
        };
        let size = v["size"]
            .as_u64()
            .ok_or_else(|| anyhow::anyhow!("size fehlt"))? as usize;
        Ok(Self {
            mean: triple("image_mean")?,
            std: triple("image_std")?,
            size,
        })
    }

    /// RGB (Zeilen, 3 Byte je Pixel) nach CHW-Gleitkomma: `(p / 255 - mittel) / streuung`.
    pub fn to_chw(&self, rgb: &[u8], (w, h): (usize, usize)) -> Result<Vec<f32>> {
        ensure!(rgb.len() == w * h * 3, "Bildgröße passt nicht zum Puffer");
        let mut out = vec![0f32; 3 * w * h];
        for (i, px) in rgb.as_chunks::<3>().0.iter().enumerate() {
            for c in 0..3 {
                out[c * w * h + i] =
                    (f32::from(px[c]) * (1.0 / 255.0) - self.mean[c]) / self.std[c];
            }
        }
        Ok(out)
    }

    /// Ganzer Weg wie der Prozessor: Verkleinern der kurzen Seite, Zuschnitt in der Mitte, Normieren.
    /// `size` ersetzt die Größe aus der Konfiguration (der Test mit 180×180 nutzt das).
    pub fn process_raw(&self, rgb: &[u8], (w, h): (usize, usize), size: usize) -> Result<Vec<f32>> {
        let (nw, nh) = short_side_size(w, h, size);
        let resized = pil_resize_bilinear(rgb, (w, h), (nw, nh))?;
        let cropped = center_crop(&resized, (nw, nh), (size, size))?;
        self.to_chw(&cropped, (size, size))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_side_sizes() {
        assert_eq!(short_side_size(640, 360, 224), (398, 224));
        assert_eq!(short_side_size(640, 360, 180), (320, 180));
        assert_eq!(short_side_size(360, 640, 224), (224, 398));
        assert_eq!(short_side_size(100, 100, 224), (224, 224));
    }

    #[test]
    fn resize_keeps_constant_images_and_identity() {
        let img = vec![77u8; 40 * 30 * 3];
        let out = pil_resize_bilinear(&img, (40, 30), (13, 9)).unwrap();
        assert_eq!(out.len(), 13 * 9 * 3);
        assert!(out.iter().all(|&p| p == 77));
        let up = pil_resize_bilinear(&img, (40, 30), (50, 70)).unwrap();
        assert!(up.iter().all(|&p| p == 77));
        let same = pil_resize_bilinear(&img, (40, 30), (40, 30)).unwrap();
        assert_eq!(same, img);
        assert!(pil_resize_bilinear(&img, (40, 31), (13, 9)).is_err());
    }

    #[test]
    fn resize_halving_averages_pairs() {
        // Halbierung: Träger 2, Gewichte 0,75 0,75 0,25 am Rand neu normiert (Summe 1,75):
        // links 100 * 0,25 / 1,75 = 14,3 und rechts (75 + 75) / 1,75 = 85,7, je auf 8 Bit gerundet.
        let row: Vec<u8> = [0u8, 0, 100, 100].iter().flat_map(|&v| [v, v, v]).collect();
        let out = pil_resize_bilinear(&row, (4, 1), (2, 1)).unwrap();
        assert_eq!(out[0], 14);
        assert_eq!(out[3], 86);
    }

    #[test]
    fn crop_takes_the_middle() {
        let w = 6;
        let src: Vec<u8> = (0..w * 2).flat_map(|x| [x as u8; 3]).collect();
        let out = center_crop(&src, (w, 2), (2, 2)).unwrap();
        let first: Vec<u8> = out.iter().step_by(3).copied().collect();
        assert_eq!(first, vec![2, 3, 8, 9]);
        assert!(center_crop(&src, (w, 2), (7, 2)).is_err());
    }

    #[test]
    fn normalise_values_and_config() {
        let n = Normalise::default();
        let v = n.to_chw(&[255, 0, 255], (1, 1)).unwrap();
        assert!((v[0] - (1.0 - 0.485) / 0.229).abs() < 1e-5);
        assert!((v[1] - (-0.456) / 0.224).abs() < 1e-5);
        let json = r#"{"image_mean":[0.5,0.5,0.5],"image_std":[0.25,0.25,0.25],"size":224}"#;
        let m = Normalise::from_json(json).unwrap();
        assert_eq!(m.size, 224);
        assert_eq!(m.std, [0.25; 3]);
        assert!(Normalise::from_json("{}").is_err());
    }
}
