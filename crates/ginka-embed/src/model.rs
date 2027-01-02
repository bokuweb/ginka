//! ModernBERT, as far as embedding one text needs it.

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;

/// What keeps a division by a text's own variance or length finite.
const EPSILON: f32 = 1e-5;

/// One block: every token looks at the others, then at itself.
struct Layer {
    /// Absent on the first layer, whose input is normalized already.
    attention_norm: Option<Vec<f32>>,
    /// Query, key and value in one matrix.
    attention_in: Vec<f32>,
    attention_out: Vec<f32>,
    inner_norm: Vec<f32>,
    /// Twice the inner width: a half that is activated and a half that gates.
    inner_in: Vec<f32>,
    inner_out: Vec<f32>,
    /// Whether a token looks at the whole text rather than at its neighbours.
    global: bool,
}

/// The model's weights.
pub struct Model {
    width: usize,
    heads: usize,
    inner: usize,
    /// How far a token looks on each side in a layer that is not global.
    reach: usize,
    /// The base of the rotations that tell positions apart, in global layers
    /// and in the others.
    bases: [f32; 2],
    table: Vec<f32>,
    table_norm: Vec<f32>,
    layers: Vec<Layer>,
    last_norm: Vec<f32>,
}

impl Model {
    /// Read a `config.json` and the `model.safetensors` beside it.
    pub fn read(config: &[u8], weights: &[u8]) -> Result<Self> {
        let config: Value =
            serde_json::from_slice(config).context("the model's config is not JSON")?;
        let size = |name: &str| {
            config[name]
                .as_u64()
                .and_then(|size| usize::try_from(size).ok())
                .filter(|size| *size > 0)
                .with_context(|| format!("the model's config has no {name}"))
        };
        let base = |name: &str| {
            config[name]
                .as_f64()
                .map(|base| base as f32)
                .with_context(|| format!("the model's config has no {name}"))
        };
        let (width, heads, inner) = (
            size("hidden_size")?,
            size("num_attention_heads")?,
            size("intermediate_size")?,
        );
        ensure!(
            width.is_multiple_of(2 * heads),
            "{width} cannot be split between {heads} heads"
        );
        let weights = Weights::read(weights)?;
        let every = size("global_attn_every_n_layers")?;
        let layers = (0..size("num_hidden_layers")?)
            .map(|at| {
                let weight = |name: &str, len: usize| {
                    weights.tensor(&format!("layers.{at}.{name}.weight"), len)
                };
                Ok(Layer {
                    attention_norm: (at > 0).then(|| weight("attn_norm", width)).transpose()?,
                    attention_in: weight("attn.Wqkv", 3 * width * width)?,
                    attention_out: weight("attn.Wo", width * width)?,
                    inner_norm: weight("mlp_norm", width)?,
                    inner_in: weight("mlp.Wi", 2 * inner * width)?,
                    inner_out: weight("mlp.Wo", width * inner)?,
                    global: at.is_multiple_of(every),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            width,
            heads,
            inner,
            reach: size("local_attention")? / 2,
            bases: [base("global_rope_theta")?, base("local_rope_theta")?],
            table: weights.tensor(
                "embeddings.tok_embeddings.weight",
                size("vocab_size")? * width,
            )?,
            table_norm: weights.tensor("embeddings.norm.weight", width)?,
            layers,
            last_norm: weights.tensor("final_norm.weight", width)?,
        })
    }

    /// The mean of what the model makes of each token, scaled to length one.
    /// A token the model does not know is passed over.
    pub fn embed(&self, tokens: &[u32]) -> Vec<f32> {
        let width = self.width;
        let mut x: Vec<f32> = tokens
            .iter()
            .filter_map(|token| {
                let at = (*token as usize).checked_mul(width)?;
                self.table.get(at..at + width)
            })
            .flatten()
            .copied()
            .collect();
        let count = x.len() / width;
        if count == 0 {
            return vec![0.0; width];
        }
        normalize(&mut x, &self.table_norm);
        let turns = self.bases.map(|base| self.turns(count, base));
        let (mut h, mut wide, mut out) = (Vec::new(), Vec::new(), Vec::new());
        for layer in &self.layers {
            h.clone_from(&x);
            if let Some(norm) = &layer.attention_norm {
                normalize(&mut h, norm);
            }
            apply(&layer.attention_in, &h, width, &mut wide);
            self.attend(
                &wide,
                layer.global,
                &turns[usize::from(!layer.global)],
                &mut h,
            );
            apply(&layer.attention_out, &h, width, &mut out);
            add(&mut x, &out);

            h.clone_from(&x);
            normalize(&mut h, &layer.inner_norm);
            apply(&layer.inner_in, &h, width, &mut wide);
            h.clear();
            for row in wide.chunks_exact(2 * self.inner) {
                let (active, gate) = row.split_at(self.inner);
                h.extend(active.iter().zip(gate).map(|(x, gate)| gelu(*x) * gate));
            }
            apply(&layer.inner_out, &h, self.inner, &mut out);
            add(&mut x, &out);
        }
        normalize(&mut x, &self.last_norm);
        let mut mean = vec![0.0; width];
        for row in x.chunks_exact(width) {
            add(&mut mean, row);
        }
        let length = sum(&mean, |x| x * x).sqrt().max(f32::MIN_POSITIVE);
        mean.iter_mut().for_each(|x| *x /= length);
        mean
    }

    /// The sine and cosine each position is turned by, for each pair of a
    /// head's numbers.
    fn turns(&self, count: usize, base: f32) -> Vec<(f32, f32)> {
        let pairs = self.width / self.heads / 2;
        (0..count)
            .flat_map(|at| {
                (0..pairs)
                    .map(move |pair| (at as f32 / base.powf(pair as f32 / pairs as f32)).sin_cos())
            })
            .collect()
    }

    /// Let every token gather from the tokens it can see, head by head.
    fn attend(&self, qkv: &[f32], global: bool, turns: &[(f32, f32)], into: &mut Vec<f32>) {
        let (width, size) = (self.width, self.width / self.heads);
        let (stride, pairs) = (3 * width, size / 2);
        let count = qkv.len() / stride;
        let scale = (size as f32).sqrt().recip();
        into.clear();
        into.resize(count * width, 0.0);
        let (mut queries, mut keys) = (vec![0.0; count * size], vec![0.0; count * size]);
        let mut scores = vec![0.0; count * count];
        for head in 0..self.heads {
            for (part, rows) in [&mut queries, &mut keys].into_iter().enumerate() {
                for (at, row) in rows.chunks_exact_mut(size).enumerate() {
                    let from = &qkv[at * stride + part * width + head * size..][..size];
                    for (pair, (sin, cos)) in turns[at * pairs..][..pairs].iter().enumerate() {
                        let (x, y) = (from[pair], from[pair + pairs]);
                        row[pair] = x * cos - y * sin;
                        row[pair + pairs] = y * cos + x * sin;
                    }
                }
            }
            multiply(
                [count, size, count],
                (&queries, [size, 1]),
                (&keys, [1, size]),
                (&mut scores, [count, 1]),
            );
            for (at, row) in scores.chunks_exact_mut(count).enumerate() {
                let seen = if global {
                    0..count
                } else {
                    at.saturating_sub(self.reach)..(at + self.reach + 1).min(count)
                };
                row[..seen.start].fill(0.0);
                row[seen.end..].fill(0.0);
                let row = &mut row[seen];
                let most = row.iter().fold(f32::MIN, |most, x| most.max(*x));
                row.iter_mut().for_each(|x| *x = exp((*x - most) * scale));
                let all = sum(row, |x| x);
                row.iter_mut().for_each(|x| *x /= all);
            }
            multiply(
                [count, count, size],
                (&scores, [count, 1]),
                (&qkv[2 * width + head * size..], [stride, 1]),
                (&mut into[head * size..], [width, 1]),
            );
        }
    }
}

/// The tensors of a `safetensors` file.
struct Weights<'a> {
    index: Value,
    data: &'a [u8],
}

impl<'a> Weights<'a> {
    fn read(file: &'a [u8]) -> Result<Self> {
        let (length, rest) = file
            .split_first_chunk::<8>()
            .context("the model's weights are cut short")?;
        let (index, data) = usize::try_from(u64::from_le_bytes(*length))
            .ok()
            .and_then(|length| rest.split_at_checked(length))
            .context("the model's weights are cut short")?;
        Ok(Self {
            index: serde_json::from_slice(index).context("the model's weights have no index")?,
            data,
        })
    }

    /// The `len` numbers called `name`.
    fn tensor(&self, name: &str, len: usize) -> Result<Vec<f32>> {
        let entry = &self.index[name];
        ensure!(entry["dtype"] == "F32", "the model has no {name} in F32");
        let at = |end: usize| usize::try_from(entry["data_offsets"][end].as_u64()?).ok();
        let bytes = at(0)
            .zip(at(1))
            .and_then(|(from, to)| self.data.get(from..to))
            .filter(|bytes| bytes.len() == 4 * len)
            .with_context(|| format!("the model's {name} is not of the size its config says"))?;
        Ok(bytes
            .as_chunks()
            .0
            .iter()
            .map(|number| f32::from_le_bytes(*number))
            .collect())
    }
}

/// `into` = each row of `rows`, `width` long, multiplied by `matrix`.
fn apply(matrix: &[f32], rows: &[f32], width: usize, into: &mut Vec<f32>) {
    let (count, out) = (rows.len() / width, matrix.len() / width);
    into.clear();
    into.resize(count * out, 0.0);
    multiply(
        [count, width, out],
        (rows, [width, 1]),
        (matrix, [1, width]),
        (into, [out, 1]),
    );
}

/// `c` = `a` · `b`, for `a` of `m` × `k` and `b` of `k` × `n`. Each comes with
/// how far apart its rows and its columns lie.
#[allow(unsafe_code)]
fn multiply(
    [m, k, n]: [usize; 3],
    (a, a_strides): (&[f32], [usize; 2]),
    (b, b_strides): (&[f32], [usize; 2]),
    (c, c_strides): (&mut [f32], [usize; 2]),
) {
    let fits = |len: usize, rows: usize, columns: usize, [row, column]: [usize; 2]| {
        rows > 0 && columns > 0 && (rows - 1) * row + (columns - 1) * column < len
    };
    assert!(
        fits(a.len(), m, k, a_strides)
            && fits(b.len(), k, n, b_strides)
            && fits(c.len(), m, n, c_strides)
    );
    let [(a_row, a_column), (b_row, b_column), (c_row, c_column)] =
        [a_strides, b_strides, c_strides].map(|[row, column]| (row as isize, column as isize));
    // SAFETY: every element gemm reads of `a` and `b` and writes of `c` lies
    // within its slice, as checked above, and `c` is borrowed for writing, so
    // it overlaps neither. `read_dst` is false, so `c` is only written.
    unsafe {
        gemm::gemm(
            m,
            n,
            k,
            c.as_mut_ptr(),
            c_column,
            c_row,
            false,
            a.as_ptr(),
            a_column,
            a_row,
            b.as_ptr(),
            b_column,
            b_row,
            0.0,
            1.0,
            false,
            false,
            false,
            gemm::Parallelism::None,
        );
    }
}

/// Add `more` to `x`, number by number.
fn add(x: &mut [f32], more: &[f32]) {
    for (x, more) in x.iter_mut().zip(more) {
        *x += more;
    }
}

/// Bring each row to mean 0 and variance 1, then scale it by `weight`.
fn normalize(rows: &mut [f32], weight: &[f32]) {
    let count = weight.len() as f32;
    for row in rows.chunks_exact_mut(weight.len()) {
        let mean = sum(row, |x| x) / count;
        let variance = sum(row, |x| (x - mean) * (x - mean)) / count;
        let scale = (variance + EPSILON).sqrt().recip();
        for (x, weight) in row.iter_mut().zip(weight) {
            *x = (*x - mean) * scale * weight;
        }
    }
}

/// The sum of `of` over `row`, in lanes a processor can add at once.
#[inline(always)]
fn sum(row: &[f32], of: impl Fn(f32) -> f32) -> f32 {
    let mut lanes = [0.0; 16];
    let (chunks, rest) = row.as_chunks::<16>();
    for chunk in chunks {
        for (lane, x) in lanes.iter_mut().zip(chunk) {
            *lane += of(*x);
        }
    }
    lanes.iter().sum::<f32>() + rest.iter().map(|x| of(*x)).sum::<f32>()
}

/// eˣ for x ≤ 0, to within a part in a hundred thousand, in steps the compiler
/// can take for many numbers at once.
#[inline(always)]
fn exp(x: f32) -> f32 {
    // Adding this leaves the nearest whole number in the low bits.
    const ROUND: f32 = 12_582_912.0;
    let x = x.max(-87.0) * std::f32::consts::LOG2_E;
    let whole = x + ROUND;
    let part = (x - (whole - ROUND)) * std::f32::consts::LN_2;
    let power = f32::from_bits((whole.to_bits() << 23).wrapping_add(127 << 23));
    let series = part / 720.0 + 1.0 / 120.0;
    let series = part * series + 1.0 / 24.0;
    let series = part * series + 1.0 / 6.0;
    let series = part * series + 0.5;
    power * (part * (part * series + 1.0) + 1.0)
}

/// x·Φ(x), by Abramowitz and Stegun's formula 7.1.26 for the error function.
#[inline(always)]
fn gelu(x: f32) -> f32 {
    let z = x.abs() * std::f32::consts::FRAC_1_SQRT_2;
    let t = (1.0 + 0.327_591_1 * z).recip();
    let series = 1.061_405_4 * t - 1.453_152;
    let series = series * t + 1.421_413_7;
    let series = series * t - 0.284_496_74;
    let series = series * t + 0.254_829_6;
    x.max(0.0) - 0.5 * x.abs() * series * t * exp(-z * z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A model of the same shape, small, with weights from a formula.
    fn tiny() -> (Value, Vec<u8>) {
        let (width, inner, vocabulary) = (32, 48, 40);
        let mut tensors = vec![
            (
                "embeddings.tok_embeddings.weight".to_string(),
                vocabulary * width,
            ),
            ("embeddings.norm.weight".to_string(), width),
            ("final_norm.weight".to_string(), width),
        ];
        for layer in 0..4 {
            for (name, len) in [
                ("attn_norm", width),
                ("attn.Wqkv", 3 * width * width),
                ("attn.Wo", width * width),
                ("mlp_norm", width),
                ("mlp.Wi", 2 * inner * width),
                ("mlp.Wo", width * inner),
            ] {
                if layer > 0 || name != "attn_norm" {
                    tensors.push((format!("layers.{layer}.{name}.weight"), len));
                }
            }
        }
        let (mut index, mut data) = (serde_json::Map::new(), Vec::<u8>::new());
        for (nth, (name, len)) in tensors.into_iter().enumerate() {
            let from = data.len();
            for at in 0..len {
                let value = if name.contains("norm") {
                    0.5 + (at % 3) as f32 * 0.25
                } else {
                    ((at * at * 7 + at * 31 + nth * 17) % 101) as f32 / 101.0 - 0.5
                };
                data.extend(value.to_le_bytes());
            }
            let shape = match name.as_str() {
                _ if name.contains("norm") => vec![width],
                _ if name.contains("mlp.Wo") => vec![width, inner],
                _ => vec![len / width, width],
            };
            index.insert(
                name,
                json!({"dtype": "F32", "shape": shape, "data_offsets": [from, data.len()]}),
            );
        }
        let index = Value::Object(index).to_string();
        let mut file = (index.len() as u64).to_le_bytes().to_vec();
        file.extend(index.as_bytes());
        file.extend(data);
        let config = json!({
            "hidden_size": width, "num_attention_heads": 2, "intermediate_size": inner,
            "num_hidden_layers": 4, "vocab_size": vocabulary, "local_attention": 4,
            "global_attn_every_n_layers": 3, "global_rope_theta": 160000.0,
            "local_rope_theta": 10000.0,
        });
        (config, file)
    }

    #[test]
    fn a_text_gets_the_vector_another_implementation_gives_it() {
        let (config, weights) = tiny();
        let model = Model::read(config.to_string().as_bytes(), &weights).unwrap();
        let found = model.embed(&[1, 7, 20, 33, 5, 5, 39, 12, 28, 2]);
        // From the ModernBERT of candle-transformers 0.11, on the same weights.
        let expected = [
            0.03789, 0.1057, -0.63484, 0.00244, 0.15072, -0.13068, 0.04286, -0.03877, 0.25324,
            0.22279, -0.05111, -0.00642, 0.17704, -0.18243, 0.2602, -0.14871, 0.06056, -0.32716,
            0.00061, -0.12964, 0.03593, 0.03872, -0.00766, -0.27847, 0.06992, -0.05324, 0.00897,
            0.03675, -0.09483, 0.12629, 0.11105, -0.12663,
        ];
        for (found, expected) in found.iter().zip(expected) {
            assert!((found - expected).abs() < 1e-4, "{found} for {expected}");
        }
        assert_eq!(found.len(), expected.len());
        // A token that is not in the table is passed over; no text is nothing.
        assert_eq!(model.embed(&[1, 2]), model.embed(&[1, 4_000_000_000, 2]));
        assert!(model.embed(&[]).iter().all(|x| *x == 0.0));
    }

    #[test]
    fn weights_that_do_not_fit_the_config_are_refused() {
        let (mut config, weights) = tiny();
        let read = |config: &Value, weights: &[u8]| {
            Model::read(config.to_string().as_bytes(), weights).is_err()
        };
        assert!(read(&config, &weights[..weights.len() - 1]));
        assert!(read(&config, &weights[..4]));
        config["hidden_size"] = json!(64);
        assert!(read(&config, &weights));
        config["num_attention_heads"] = json!(5);
        assert!(read(&config, &weights));
    }

    #[test]
    fn the_quick_functions_are_close_to_the_exact_ones() {
        for step in 0..2_000 {
            let x = step as f32 * 0.01;
            let (found, exact) = (exp(-x), (-x).exp());
            assert!((found - exact).abs() <= exact * 1e-5, "exp(-{x})");
        }
        // Φ(1) = 0.841345, Φ(2) = 0.977250.
        for (x, expected) in [
            (0.0, 0.0),
            (1.0, 0.841_345),
            (-1.0, -0.158_655),
            (2.0, 1.9545),
        ] {
            assert!((gelu(x) - expected).abs() < 1e-5, "gelu({x})");
        }
    }
}
