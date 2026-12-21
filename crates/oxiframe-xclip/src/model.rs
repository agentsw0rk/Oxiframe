//! X-CLIP (`microsoft/xclip-base-patch32`) in candle, nach `modeling_x_clip.py` der Transformers (nur gelesen).
//!
//! Videozweig: Patch-Conv2d, CLS, Positionseinbettung, `pre_layernorm`, 12 Blöcke mit Cross-Frame-Message-Token,
//! `post_layernorm`, `visual_projection`, Multi-frame Integration Transformer (MIT) mit Mittelwert über die Frames.
//! Dazu der Textzweig (CLIP-Text-Transformer), der Prompt-Generator und `logit_scale` für den Referenztest.
//! Gerechnet wird in f32 auf der CPU.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use candle_core::{D, DType, Device, Tensor};
use candle_nn::{LayerNorm, Module, VarBuilder, ops};

/// FNV-1a mit 128 Bit über die Gewichtsdatei; gleiche Rechnung wie `Embedder::load` im Hauptcrate.
fn fnv128(bytes: &[u8]) -> [u8; 16] {
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut h: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    for &b in bytes {
        h = (h ^ u128::from(b)).wrapping_mul(PRIME);
    }
    h.to_le_bytes()
}

/// Abmessungen (aus `config.json`).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub vision_dim: usize,
    pub vision_layers: usize,
    pub vision_heads: usize,
    pub vision_mlp: usize,
    pub patch_size: usize,
    pub image_size: usize,
    pub num_frames: usize,
    pub projection_dim: usize,
    pub mit_dim: usize,
    pub mit_mlp: usize,
    pub mit_layers: usize,
    pub mit_heads: usize,
    pub text_dim: usize,
    pub text_layers: usize,
    pub text_heads: usize,
    pub text_mlp: usize,
    pub text_vocab: usize,
    pub text_positions: usize,
    pub prompt_layers: usize,
    pub prompt_heads: usize,
    pub eps: f64,
}

impl Config {
    /// Liest `config.json` von X-CLIP und prüft, dass es eine Quick-GELU-Konfiguration ist.
    pub fn from_json(text: &str) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_str(text).context("config.json ungültig")?;
        let num = |path: &[&str]| -> Result<usize> {
            let mut cur = &v;
            for key in path {
                cur = &cur[*key];
            }
            cur.as_u64()
                .map(|x| x as usize)
                .with_context(|| format!("config.json: {} fehlt", path.join(".")))
        };
        let (vision, text_cfg) = ("vision_config", "text_config");
        for act in [
            v[vision]["hidden_act"].as_str(),
            v[text_cfg]["hidden_act"].as_str(),
            v["prompt_hidden_act"].as_str(),
        ] {
            ensure!(act == Some("quick_gelu"), "nur quick_gelu unterstützt");
        }
        let eps = v[vision]["layer_norm_eps"]
            .as_f64()
            .context("layer_norm_eps fehlt")?;
        Ok(Self {
            vision_dim: num(&[vision, "hidden_size"])?,
            vision_layers: num(&[vision, "num_hidden_layers"])?,
            vision_heads: num(&[vision, "num_attention_heads"])?,
            vision_mlp: num(&[vision, "intermediate_size"])?,
            patch_size: num(&[vision, "patch_size"])?,
            image_size: num(&[vision, "image_size"])?,
            num_frames: num(&[vision, "num_frames"])?,
            projection_dim: num(&["projection_dim"])?,
            mit_dim: num(&[vision, "mit_hidden_size"])?,
            mit_mlp: num(&[vision, "mit_intermediate_size"])?,
            mit_layers: num(&[vision, "mit_num_hidden_layers"])?,
            mit_heads: num(&[vision, "mit_num_attention_heads"])?,
            text_dim: num(&[text_cfg, "hidden_size"])?,
            text_layers: num(&[text_cfg, "num_hidden_layers"])?,
            text_heads: num(&[text_cfg, "num_attention_heads"])?,
            text_mlp: num(&[text_cfg, "intermediate_size"])?,
            text_vocab: num(&[text_cfg, "vocab_size"])?,
            text_positions: num(&[text_cfg, "max_position_embeddings"])?,
            prompt_layers: num(&["prompt_layers"])?,
            prompt_heads: num(&["prompt_num_attention_heads"])?,
            eps,
        })
    }
}

/// Welche Teile geladen werden. Der Videovektor braucht keinen Text (Plan, Stufe A, Abschnitt 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parts {
    /// `vision_model`, `visual_projection`, `mit` (rund 506 MB der Tensordaten).
    VideoOnly,
    /// Zusätzlich Textzweig, Prompt-Generator und `logit_scale` (nur für den Logit-Abgleich).
    VideoAndText,
}

fn quick_gelu(x: &Tensor) -> Result<Tensor> {
    Ok((x * ops::sigmoid(&(x * 1.702f64)?)?)?)
}

/// Linear mit Gewicht `[aus, ein]` (PyTorch-Form); rechnet über 2D-Matrizen.
struct Lin {
    weight: Tensor,
    bias: Option<Tensor>,
}

impl Lin {
    fn load(vb: &VarBuilder, input: usize, output: usize, bias: bool) -> Result<Self> {
        Ok(Self {
            weight: vb.get((output, input), "weight")?,
            bias: if bias {
                Some(vb.get(output, "bias")?)
            } else {
                None
            },
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let dims = x.dims().to_vec();
        let (rows, input) = (
            dims[..dims.len() - 1].iter().product::<usize>(),
            dims[dims.len() - 1],
        );
        let mut y = x.reshape((rows, input))?.matmul(&self.weight.t()?)?;
        if let Some(b) = &self.bias {
            y = y.broadcast_add(b)?;
        }
        let mut out = dims;
        *out.last_mut().expect("mindestens eine Dimension") = self.weight.dim(0)?;
        Ok(y.reshape(out)?)
    }
}

fn layer_norm(dim: usize, eps: f64, vb: VarBuilder) -> Result<LayerNorm> {
    Ok(candle_nn::layer_norm(dim, eps, vb)?)
}

/// Mehrkopf-Aufmerksamkeit (`XCLIPAttention` und `XCLIPCrossAttention`): Skalierung `head_dim^-0.5` nach dem
/// Produkt Q·K, Softmax in f32, ohne Maske oder mit additiver Maske.
struct Attention {
    q: Lin,
    k: Lin,
    v: Lin,
    out: Lin,
    heads: usize,
    scale: f64,
}

impl Attention {
    /// `qkv_bias`: die Aufmerksamkeit der Bildschichten hat Bias, die Querattention des Prompt-Generators nicht.
    fn load(
        vb: &VarBuilder,
        dim: usize,
        heads: usize,
        qkv_bias: bool,
        out_name: &str,
    ) -> Result<Self> {
        ensure!(dim.is_multiple_of(heads), "Kopfzahl passt nicht zur Breite");
        Ok(Self {
            q: Lin::load(&vb.pp("q_proj"), dim, dim, qkv_bias)?,
            k: Lin::load(&vb.pp("k_proj"), dim, dim, qkv_bias)?,
            v: Lin::load(&vb.pp("v_proj"), dim, dim, qkv_bias)?,
            out: Lin::load(&vb.pp(out_name), dim, dim, true)?,
            heads,
            scale: ((dim / heads) as f64).powf(-0.5),
        })
    }

    fn split(&self, x: &Tensor) -> Result<Tensor> {
        let (b, t, d) = x.dims3()?;
        Ok(x.reshape((b, t, self.heads, d / self.heads))?
            .transpose(1, 2)?
            .contiguous()?)
    }

    fn forward(
        &self,
        queries: &Tensor,
        keys_values: &Tensor,
        mask: Option<&Tensor>,
    ) -> Result<Tensor> {
        let (b, tq, d) = queries.dims3()?;
        let q = self.split(&self.q.forward(queries)?)?;
        let k = self.split(&self.k.forward(keys_values)?)?;
        let v = self.split(&self.v.forward(keys_values)?)?;
        let mut scores = (q.matmul(&k.transpose(2, 3)?.contiguous()?)? * self.scale)?;
        if let Some(m) = mask {
            scores = scores.broadcast_add(m)?;
        }
        let weights = ops::softmax(&scores, D::Minus1)?;
        let ctx = weights.matmul(&v)?.transpose(1, 2)?.reshape((b, tq, d))?;
        self.out.forward(&ctx)
    }
}

struct Mlp {
    fc1: Lin,
    fc2: Lin,
}

impl Mlp {
    fn load(vb: &VarBuilder, dim: usize, hidden: usize) -> Result<Self> {
        Ok(Self {
            fc1: Lin::load(&vb.pp("fc1"), dim, hidden, true)?,
            fc2: Lin::load(&vb.pp("fc2"), hidden, dim, true)?,
        })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        self.fc2.forward(&quick_gelu(&self.fc1.forward(x)?)?)
    }
}

/// Gewöhnliche Encoder-Schicht (`XCLIPEncoderLayer`): Vor-LayerNorm, Aufmerksamkeit, MLP, je mit Residual.
struct EncoderLayer {
    ln1: LayerNorm,
    attn: Attention,
    ln2: LayerNorm,
    mlp: Mlp,
}

impl EncoderLayer {
    fn load(vb: &VarBuilder, dim: usize, heads: usize, hidden: usize, eps: f64) -> Result<Self> {
        Ok(Self {
            ln1: layer_norm(dim, eps, vb.pp("layer_norm1"))?,
            attn: Attention::load(&vb.pp("self_attn"), dim, heads, true, "out_proj")?,
            ln2: layer_norm(dim, eps, vb.pp("layer_norm2"))?,
            mlp: Mlp::load(&vb.pp("mlp"), dim, hidden)?,
        })
    }

    fn forward(&self, x: &Tensor, mask: Option<&Tensor>) -> Result<Tensor> {
        let n = self.ln1.forward(x)?;
        let x = (x + self.attn.forward(&n, &n, mask)?)?;
        let n = self.ln2.forward(&x)?;
        Ok((&x + self.mlp.forward(&n)?)?)
    }
}

/// Bildschicht mit Cross-Frame-Kommunikation (`XCLIPVisionEncoderLayer`, im Original `CrossFramelAttentionBlock`).
struct VisionLayer {
    base: EncoderLayer,
    message_fc: Lin,
    message_ln: LayerNorm,
    message_attn: Attention,
}

impl VisionLayer {
    fn load(vb: &VarBuilder, c: &Config) -> Result<Self> {
        let d = c.vision_dim;
        Ok(Self {
            base: EncoderLayer::load(vb, d, c.vision_heads, c.vision_mlp, c.eps)?,
            message_fc: Lin::load(&vb.pp("message_fc"), d, d, true)?,
            message_ln: layer_norm(d, c.eps, vb.pp("message_ln"))?,
            message_attn: Attention::load(
                &vb.pp("message_attn"),
                d,
                c.vision_heads,
                true,
                "out_proj",
            )?,
        })
    }

    /// `x`: `[B·F, T, D]` (Frames eines Videos hintereinander).
    fn forward(&self, x: &Tensor, frames: usize) -> Result<Tensor> {
        let (bf, t, d) = x.dims3()?;
        let videos = bf / frames;
        // Message-Token aus dem CLS jedes Frames, Austausch über die Frames eines Videos.
        let cls = x.narrow(1, 0, 1)?.reshape((bf, d))?;
        let msg = self
            .message_fc
            .forward(&cls)?
            .reshape((videos, frames, d))?;
        let n = self.message_ln.forward(&msg)?;
        let msg = (&msg + self.message_attn.forward(&n, &n, None)?)?;
        let msg = msg.reshape((bf, 1, d))?;
        // Als zusätzlicher Token anhängen, über t + 1 Token aufmerksam sein, danach wieder abschneiden.
        let x = Tensor::cat(&[x, &msg], 1)?;
        let n = self.base.ln1.forward(&x)?;
        let x = (&x + self.base.attn.forward(&n, &n, None)?)?;
        let x = x.narrow(1, 0, t)?;
        let n = self.base.ln2.forward(&x)?;
        Ok((&x + self.base.mlp.forward(&n)?)?)
    }
}

struct Vision {
    patch: Tensor,
    class: Tensor,
    position: Tensor,
    pre_ln: LayerNorm,
    layers: Vec<VisionLayer>,
    post_ln: LayerNorm,
}

/// Bikubische Größenänderung eines Gitters `[in_h, in_w, c]` nach `[out_h, out_w, c]` wie
/// `torch.nn.functional.interpolate(mode="bicubic", align_corners=False)` (Koeffizient -0,75, Ränder
/// geklemmt, ohne Antialiasing).
pub fn bicubic_resize(
    src: &[f32],
    (in_h, in_w): (usize, usize),
    c: usize,
    (out_h, out_w): (usize, usize),
) -> Vec<f32> {
    const A: f64 = -0.75;
    let near = |x: f64| ((A + 2.0) * x - (A + 3.0)) * x * x + 1.0;
    let far = |x: f64| ((A * x - 5.0 * A) * x + 8.0 * A) * x - 4.0 * A;
    let taps = |t: f64| [far(t + 1.0), near(t), near(1.0 - t), far(2.0 - t)];
    // Je Ausgabeposition: vier geklemmte Eingabepositionen und Gewichte.
    let axis = |n_in: usize, n_out: usize| -> Vec<([usize; 4], [f64; 4])> {
        let scale = n_in as f64 / n_out as f64;
        (0..n_out)
            .map(|o| {
                let s = scale * (o as f64 + 0.5) - 0.5;
                let f = s.floor();
                let idx =
                    [-1i64, 0, 1, 2].map(|k| (f as i64 + k).clamp(0, n_in as i64 - 1) as usize);
                (idx, taps(s - f))
            })
            .collect()
    };
    let (ys, xs) = (axis(in_h, out_h), axis(in_w, out_w));
    let mut out = vec![0f32; out_h * out_w * c];
    for (oy, (yi, yw)) in ys.iter().enumerate() {
        for (ox, (xi, xw)) in xs.iter().enumerate() {
            for ch in 0..c {
                let mut acc = 0f64;
                for (ky, &y) in yi.iter().enumerate() {
                    let mut row = 0f64;
                    for (kx, &x) in xi.iter().enumerate() {
                        row += f64::from(src[(y * in_w + x) * c + ch]) * xw[kx];
                    }
                    acc += row * yw[ky];
                }
                out[(oy * out_w + ox) * c + ch] = acc as f32;
            }
        }
    }
    out
}

impl Vision {
    fn load(vb: &VarBuilder, c: &Config) -> Result<Self> {
        let d = c.vision_dim;
        let emb = vb.pp("embeddings");
        let positions = (c.image_size / c.patch_size).pow(2) + 1;
        Ok(Self {
            patch: emb
                .pp("patch_embedding")
                .get((d, 3, c.patch_size, c.patch_size), "weight")?,
            class: emb.get(d, "class_embedding")?,
            position: emb.pp("position_embedding").get((positions, d), "weight")?,
            pre_ln: layer_norm(d, c.eps, vb.pp("pre_layernorm"))?,
            layers: (0..c.vision_layers)
                .map(|i| VisionLayer::load(&vb.pp(format!("encoder.layers.{i}")), c))
                .collect::<Result<_>>()?,
            post_ln: layer_norm(d, c.eps, vb.pp("post_layernorm"))?,
        })
    }

    /// Positionseinbettung `[1, 1 + gh·gw, D]`; bei anderer Gittergröße bikubisch angepasst (`interpolate_pos_encoding`).
    fn positions(&self, grid_h: usize, grid_w: usize, interpolate: bool) -> Result<Tensor> {
        let (n, d) = self.position.dims2()?;
        let side = ((n - 1) as f64).sqrt().round() as usize;
        ensure!(
            side * side + 1 == n,
            "Positionseinbettung ist nicht quadratisch"
        );
        if grid_h == side && grid_w == side {
            return Ok(self.position.unsqueeze(0)?);
        }
        ensure!(
            interpolate,
            "Bildgröße {}×{} Patches passt nicht zum Modell ({side}×{side}); `interpolate` nötig",
            grid_h,
            grid_w
        );
        let cls = self.position.narrow(0, 0, 1)?;
        let grid: Vec<f32> = self
            .position
            .narrow(0, 1, n - 1)?
            .flatten_all()?
            .to_vec1()?;
        let new = bicubic_resize(&grid, (side, side), d, (grid_h, grid_w));
        let new = Tensor::from_vec(new, (grid_h * grid_w, d), self.position.device())?;
        Ok(Tensor::cat(&[&cls, &new], 0)?.unsqueeze(0)?)
    }

    /// `pixels`: `[B·F, 3, H, W]` -> (`last_hidden_state` `[B·F, T, D]`, `pooler_output` `[B·F, D]`).
    fn forward(
        &self,
        pixels: &Tensor,
        frames: usize,
        patch: usize,
        interpolate: bool,
    ) -> Result<(Tensor, Tensor)> {
        let (n, _, h, w) = pixels.dims4()?;
        ensure!(h >= patch && w >= patch, "Bild kleiner als ein Patch");
        let x = pixels.conv2d(&self.patch, 0, patch, 1, 1)?;
        let d = x.dim(1)?;
        let x = x.flatten_from(2)?.transpose(1, 2)?;
        let class = self.class.reshape((1, 1, d))?.broadcast_as((n, 1, d))?;
        let x = Tensor::cat(&[&class, &x], 1)?.contiguous()?;
        let x = x.broadcast_add(&self.positions(h / patch, w / patch, interpolate)?)?;
        let mut x = self.pre_ln.forward(&x)?;
        for layer in &self.layers {
            x = layer.forward(&x, frames)?;
        }
        let pooled = self.post_ln.forward(&x.narrow(1, 0, 1)?.squeeze(1)?)?;
        Ok((x, pooled))
    }
}

/// Multi-frame Integration Transformer: Position, Encoder-Schichten, Residual auf die Eingabe, Mittelwert über Frames.
struct Mit {
    position: Tensor,
    layers: Vec<EncoderLayer>,
}

impl Mit {
    fn load(vb: &VarBuilder, c: &Config) -> Result<Self> {
        Ok(Self {
            position: vb.get((1, c.num_frames, c.mit_dim), "position_embedding")?,
            layers: (0..c.mit_layers)
                .map(|i| {
                    EncoderLayer::load(
                        &vb.pp(format!("encoder.layers.{i}")),
                        c.mit_dim,
                        c.mit_heads,
                        c.mit_mlp,
                        c.eps,
                    )
                })
                .collect::<Result<_>>()?,
        })
    }

    /// `x`: `[B, F, 512]` -> `[B, 512]`.
    fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut h = x.broadcast_add(&self.position)?;
        for layer in &self.layers {
            h = layer.forward(&h, None)?;
        }
        Ok((h + x)?.mean(1)?)
    }
}

struct Text {
    token: Tensor,
    position: Tensor,
    layers: Vec<EncoderLayer>,
    final_ln: LayerNorm,
    projection: Lin,
}

impl Text {
    fn load(vb: &VarBuilder, c: &Config) -> Result<Self> {
        let m = vb.pp("text_model");
        Ok(Self {
            token: m
                .pp("embeddings.token_embedding")
                .get((c.text_vocab, c.text_dim), "weight")?,
            position: m
                .pp("embeddings.position_embedding")
                .get((c.text_positions, c.text_dim), "weight")?,
            layers: (0..c.text_layers)
                .map(|i| {
                    EncoderLayer::load(
                        &m.pp(format!("encoder.layers.{i}")),
                        c.text_dim,
                        c.text_heads,
                        c.text_mlp,
                        c.eps,
                    )
                })
                .collect::<Result<_>>()?,
            final_ln: layer_norm(c.text_dim, c.eps, m.pp("final_layer_norm"))?,
            projection: Lin::load(
                &vb.pp("text_projection"),
                c.text_dim,
                c.projection_dim,
                false,
            )?,
        })
    }

    /// Eine Token-Folge (mit Anfangs- und Endtoken) -> projizierter Textvektor `[512]`. Pooling wie Transformers:
    /// Zustand am ersten Token mit dem größten Wert (das Endtoken hat die höchste Kennung).
    fn forward(&self, ids: &[u32], device: &Device) -> Result<Tensor> {
        let t = ids.len();
        ensure!(
            t > 0 && t <= self.position.dim(0)?,
            "Textlänge {t} nicht zulässig"
        );
        let idx = Tensor::from_vec(ids.to_vec(), t, device)?;
        let x = self.token.index_select(&idx, 0)?;
        let x = x
            .broadcast_add(&self.position.narrow(0, 0, t)?)?
            .unsqueeze(0)?;
        let mut mask = vec![0f32; t * t];
        for i in 0..t {
            for j in i + 1..t {
                mask[i * t + j] = f32::NEG_INFINITY;
            }
        }
        let mask = Tensor::from_vec(mask, (1, 1, t, t), device)?;
        let mut x = x;
        for layer in &self.layers {
            x = layer.forward(&x, Some(&mask))?;
        }
        let x = self.final_ln.forward(&x)?;
        let mut eos = 0;
        for (i, &id) in ids.iter().enumerate() {
            if id > ids[eos] {
                eos = i;
            }
        }
        let pooled = x.narrow(1, eos, 1)?.reshape((1, x.dim(2)?))?;
        Ok(self.projection.forward(&pooled)?.squeeze(0)?)
    }
}

struct PromptLayer {
    cross: Attention,
    norm1: LayerNorm,
    norm3: LayerNorm,
    fc1: Lin,
    fc2: Lin,
}

struct Prompts {
    visual_ln: LayerNorm,
    visual_projection: Tensor,
    ln: LayerNorm,
    layers: Vec<PromptLayer>,
    alpha: Tensor,
}

impl Prompts {
    fn load(vb: &VarBuilder, c: &Config) -> Result<Self> {
        let (p, g) = (c.projection_dim, vb.pp("prompts_generator"));
        Ok(Self {
            visual_ln: layer_norm(c.vision_dim, c.eps, vb.pp("prompts_visual_layernorm"))?,
            visual_projection: vb.get((c.vision_dim, p), "prompts_visual_projection")?,
            ln: layer_norm(p, c.eps, g.pp("layernorm"))?,
            layers: (0..c.prompt_layers)
                .map(|i| {
                    let l = g.pp(format!("decoder.{i}"));
                    Ok(PromptLayer {
                        cross: Attention::load(
                            &l.pp("cross_attn"),
                            p,
                            c.prompt_heads,
                            false,
                            "proj",
                        )?,
                        norm1: layer_norm(p, c.eps, l.pp("norm1"))?,
                        norm3: layer_norm(p, c.eps, l.pp("norm3"))?,
                        // `nn.Sequential(Linear, Aktivierung, Dropout, Linear)`: die Gewichte heißen `mlp.0` und `mlp.3`.
                        fc1: Lin::load(&l.pp("mlp.0"), p, p * 4, true)?,
                        fc2: Lin::load(&l.pp("mlp.3"), p * 4, p, true)?,
                    })
                })
                .collect::<Result<_>>()?,
            alpha: g.get(p, "alpha")?,
        })
    }

    /// `patches`: `[B, F·P, 768]`-artig (pro Frame die Patch-Token), `text`: `[B, K, 512]` -> Zusatz `[B, K, 512]`.
    fn forward(&self, text: &Tensor, visual: &Tensor) -> Result<Tensor> {
        let visual = self.ln.forward(visual)?;
        let mut text = text.clone();
        for l in &self.layers {
            let n = l.norm1.forward(&text)?;
            text = (&text + l.cross.forward(&n, &visual, None)?)?;
            let n = l.norm3.forward(&text)?;
            text = (&text + l.fc2.forward(&quick_gelu(&l.fc1.forward(&n)?)?)?)?;
        }
        Ok(text.broadcast_mul(&self.alpha)?)
    }
}

/// Ergebnis des Videozweigs.
pub struct VideoOutput {
    /// `[B·F, T, 768]`: Zustand nach dem letzten Block, vor `post_layernorm` (`vision_model_output.last_hidden_state`).
    pub last_hidden_state: Tensor,
    /// `[B, 512]`: `video_embeds` unnormiert (`get_video_features`).
    pub video_embeds: Tensor,
}

/// Der geladene Videozweig, optional mit Textzweig.
pub struct XClip {
    config: Config,
    device: Device,
    model_id: [u8; 16],
    vision: Vision,
    visual_projection: Lin,
    mit: Mit,
    text: Option<(Text, Prompts, f32)>,
}

impl XClip {
    /// Lädt `config.json` und `model.safetensors` aus `dir` (CPU, f32; Datei lesen, FNV-1a-128 als `model_id`,
    /// `VarBuilder::from_buffered_safetensors`, wie `Embedder::load`).
    pub fn load(dir: &Path, parts: Parts) -> Result<Self> {
        let cfg_text = std::fs::read_to_string(dir.join("config.json"))
            .with_context(|| format!("config.json in {} nicht lesbar", dir.display()))?;
        let config = Config::from_json(&cfg_text)?;
        let file = dir.join("model.safetensors");
        let bytes = std::fs::read(&file)
            .with_context(|| format!("Modell {} nicht lesbar", file.display()))?;
        let model_id = fnv128(&bytes);
        let device = Device::Cpu;
        let vb = VarBuilder::from_buffered_safetensors(bytes, DType::F32, &device)
            .context("Gewichte ungültig")?;
        let text = if parts == Parts::VideoAndText {
            let scale = vb.get((), "logit_scale")?.to_scalar::<f32>()?;
            Some((
                Text::load(&vb, &config)?,
                Prompts::load(&vb, &config)?,
                scale,
            ))
        } else {
            None
        };
        Ok(Self {
            vision: Vision::load(&vb.pp("vision_model"), &config)
                .context("Videozweig passt nicht zu den Gewichten")?,
            visual_projection: Lin::load(
                &vb.pp("visual_projection"),
                config.vision_dim,
                config.projection_dim,
                false,
            )?,
            mit: Mit::load(&vb.pp("mit"), &config)?,
            text,
            config,
            device,
            model_id,
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// FNV-1a-128 über `model.safetensors`.
    pub fn model_id(&self) -> [u8; 16] {
        self.model_id
    }

    /// Videozweig. `pixels`: `[B, F, 3, H, W]`, normiert (siehe [`crate::preprocess`]), `F` = `num_frames`.
    /// `interpolate`: Positionseinbettung bei abweichender Bildgröße bikubisch anpassen.
    pub fn video(&self, pixels: &Tensor, interpolate: bool) -> Result<VideoOutput> {
        let (b, f, ch, h, w) = pixels.dims5()?;
        ensure!(
            f == self.config.num_frames,
            "{f} Frames, erwartet {}",
            self.config.num_frames
        );
        ensure!(ch == 3, "{ch} Kanäle, erwartet 3");
        let flat = pixels.reshape((b * f, ch, h, w))?;
        let (last, pooled) = self
            .vision
            .forward(&flat, f, self.config.patch_size, interpolate)?;
        let proj =
            self.visual_projection
                .forward(&pooled)?
                .reshape((b, f, self.config.projection_dim))?;
        Ok(VideoOutput {
            last_hidden_state: last,
            video_embeds: self.mit.forward(&proj)?,
        })
    }

    /// `video_embeds` (unnormiert, Länge 512) für ein Stapel von Segmenten. Jedes Segment: `num_frames` Frames
    /// als CHW-Gleitkomma der Größe `3·size·size` (siehe [`crate::preprocess::Normalise`]).
    pub fn embed_segments(&self, segments: &[Vec<Vec<f32>>], size: usize) -> Result<Vec<Vec<f32>>> {
        if segments.is_empty() {
            return Ok(Vec::new());
        }
        let f = self.config.num_frames;
        let mut data = Vec::with_capacity(segments.len() * f * 3 * size * size);
        for seg in segments {
            ensure!(
                seg.len() == f,
                "Segment hat {} Frames, erwartet {f}",
                seg.len()
            );
            for frame in seg {
                ensure!(frame.len() == 3 * size * size, "Frame hat falsche Größe");
                data.extend_from_slice(frame);
            }
        }
        let pixels = Tensor::from_vec(data, (segments.len(), f, 3, size, size), &self.device)?;
        Ok(self.video(&pixels, false)?.video_embeds.to_vec2::<f32>()?)
    }

    /// Logits Video gegen Texte (`logits_per_video`, eine Zeile je Video) wie `XCLIPModel.forward`. `texts`:
    /// Token-Folgen mit Anfangs- und Endtoken. Braucht [`Parts::VideoAndText`].
    pub fn logits(
        &self,
        pixels: &Tensor,
        texts: &[Vec<u32>],
        interpolate: bool,
    ) -> Result<Vec<Vec<f32>>> {
        let Some((text, prompts, logit_scale)) = &self.text else {
            bail!("Textzweig nicht geladen (Parts::VideoAndText nötig)");
        };
        let out = self.video(pixels, interpolate)?;
        let (b, f, _, _, _) = pixels.dims5()?;
        // Bildmerkmale für den Prompt-Generator: Patch-Token (ohne CLS) vor `post_layernorm`, Mittelwert über Frames.
        let (_, t, _) = out.last_hidden_state.dims3()?;
        let patches = out.last_hidden_state.narrow(1, 1, t - 1)?;
        let patches = self.vision_prompt_features(&patches, prompts)?;
        let p = self.config.projection_dim;
        let patches = patches.reshape((b, f, t - 1, p))?.mean(1)?;
        let mut rows = Vec::with_capacity(texts.len());
        for ids in texts {
            rows.push(text.forward(ids, &self.device)?);
        }
        let text_embeds = Tensor::stack(&rows, 0)?; // [K, 512]
        let text_embeds = text_embeds
            .unsqueeze(0)?
            .broadcast_as((b, texts.len(), p))?
            .contiguous()?;
        let text_embeds = (&text_embeds + prompts.forward(&text_embeds, &patches)?)?;
        let norm = |x: &Tensor| -> Result<Tensor> {
            let n = x.sqr()?.sum_keepdim(D::Minus1)?.sqrt()?;
            Ok(x.broadcast_div(&n)?)
        };
        let video = norm(&out.video_embeds)?; // [B, 512]
        let text_embeds = norm(&text_embeds)?; // [B, K, 512]
        let scale = f64::from(*logit_scale).exp();
        let logits =
            (video.unsqueeze(1)?.broadcast_mul(&(text_embeds * scale)?)?).sum(D::Minus1)?;
        Ok(logits.to_vec2::<f32>()?)
    }

    fn vision_prompt_features(&self, patches: &Tensor, prompts: &Prompts) -> Result<Tensor> {
        let x = prompts.visual_ln.forward(patches)?;
        let (n, t, d) = x.dims3()?;
        let y = x.reshape((n * t, d))?.matmul(&prompts.visual_projection)?;
        Ok(y.reshape((n, t, self.config.projection_dim))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bicubic_identity_and_constant() {
        let grid: Vec<f32> = (0..7 * 7 * 2).map(|i| (i as f32 * 0.31).sin()).collect();
        let same = bicubic_resize(&grid, (7, 7), 2, (7, 7));
        for (a, b) in grid.iter().zip(&same) {
            assert!((a - b).abs() < 1e-6);
        }
        let flat = vec![0.25f32; 7 * 7 * 3];
        for out in [(5, 5), (3, 6), (11, 9)] {
            let r = bicubic_resize(&flat, (7, 7), 3, out);
            assert_eq!(r.len(), out.0 * out.1 * 3);
            assert!(r.iter().all(|&x| (x - 0.25).abs() < 1e-6));
        }
    }

    #[test]
    fn config_rejects_other_activations() {
        let bad = r#"{"projection_dim":512,"prompt_hidden_act":"gelu",
            "vision_config":{"hidden_act":"quick_gelu"},"text_config":{"hidden_act":"quick_gelu"}}"#;
        assert!(Config::from_json(bad).is_err());
        assert!(Config::from_json("{}").is_err());
    }

    #[test]
    fn fnv128_matches_main_crate_constants() {
        assert_eq!(
            fnv128(b""),
            0x6c62_272e_07bb_0142_62b8_2175_6295_c58d_u128.to_le_bytes()
        );
        assert_ne!(fnv128(b"a"), fnv128(b"b"));
    }
}
