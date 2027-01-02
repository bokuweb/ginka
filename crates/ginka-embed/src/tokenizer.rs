//! The model's tokenizer: a unigram model over pieces of text.

use anyhow::{Context as _, Result, ensure};
use serde_json::Value;
use std::collections::HashMap;

/// How much less likely than the rarest piece a character no piece covers is.
const UNKNOWN_PENALTY: f64 = 10.0;

/// Splits a text into the known pieces that are together the most likely,
/// and whatever no piece covers into its bytes.
pub struct Tokenizer {
    pieces: HashMap<String, (u32, f64)>,
    /// The piece that stands for each byte.
    bytes: Vec<u32>,
    unknown: f64,
    /// The longest piece, in bytes.
    longest: usize,
    begin: u32,
    end: u32,
}

/// The split of a text up to some byte: its score, where its last piece
/// starts, and which piece that is (`None` for one no piece covers).
type Reached = (f64, usize, Option<u32>);

impl Tokenizer {
    /// Read a `tokenizer.json` that holds a unigram model with byte pieces.
    pub fn read(json: &[u8]) -> Result<Self> {
        let json: Value = serde_json::from_slice(json).context("the tokenizer is not JSON")?;
        let model = &json["model"];
        ensure!(model["type"] == "Unigram", "not a unigram tokenizer");
        let vocabulary = model["vocab"]
            .as_array()
            .context("the tokenizer has no pieces")?;
        // Marks such as `<s>` are the model's own, not something a text says.
        let marks: Vec<&str> = json["added_tokens"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|token| token["content"].as_str())
            .collect();
        let mut pieces = HashMap::with_capacity(vocabulary.len());
        let mut bytes = vec![0; 256];
        let mut lowest = f64::INFINITY;
        let mut longest = 0;
        let (mut begin, mut end) = (None, None);
        for (id, entry) in vocabulary.iter().enumerate() {
            let id = u32::try_from(id)?;
            let (piece, score) = entry[0]
                .as_str()
                .zip(entry[1].as_f64())
                .with_context(|| format!("piece {id} cannot be read"))?;
            lowest = lowest.min(score);
            match piece {
                "<s>" => begin = Some(id),
                "</s>" => end = Some(id),
                _ => {}
            }
            if let Some(byte) = byte_piece(piece) {
                bytes[usize::from(byte)] = id;
            }
            if !marks.contains(&piece) {
                longest = longest.max(piece.len());
                pieces.insert(piece.to_string(), (id, score));
            }
        }
        Ok(Self {
            pieces,
            bytes,
            unknown: lowest - UNKNOWN_PENALTY,
            longest,
            begin: begin.context("the tokenizer has no <s>")?,
            end: end.context("the tokenizer has no </s>")?,
        })
    }

    /// The pieces of `text` between the marks for its beginning and end, at
    /// most `limit` in all: what does not fit is left off the end.
    pub fn encode(&self, text: &str, limit: usize) -> Vec<u32> {
        let text = text.replace(' ', "▁");
        // No piece is longer than `longest`, so text far past the limit
        // cannot matter; not splitting it keeps a huge text cheap.
        let bound = limit.saturating_mul(self.longest.max(1));
        let text = &text[..text.floor_char_boundary(bound)];
        let mut best: Vec<Option<Reached>> = vec![None; text.len() + 1];
        best[0] = Some((0.0, 0, None));
        for (start, first) in text.char_indices() {
            let Some((so_far, ..)) = best[start] else {
                continue;
            };
            let alone = start + first.len_utf8();
            let mut reach = |end: usize, score: f64, id: Option<u32>| {
                if best[end].is_none_or(|(known, ..)| score > known) {
                    best[end] = Some((score, start, id));
                }
            };
            let mut covered = false;
            let mut end = start;
            for c in text[start..].chars() {
                end += c.len_utf8();
                if end - start > self.longest {
                    break;
                }
                if let Some((id, score)) = self.pieces.get(&text[start..end]) {
                    covered |= end == alone;
                    reach(end, so_far + score, Some(*id));
                }
            }
            if !covered {
                reach(alone, so_far + self.unknown, None);
            }
        }
        let mut ids = vec![];
        let mut at = text.len();
        while let Some((_, start, id)) = best[at].filter(|_| at > 0) {
            match id {
                Some(id) => ids.push(id),
                None => ids.extend(
                    text.as_bytes()[start..at]
                        .iter()
                        .rev()
                        .map(|byte| self.bytes[usize::from(*byte)]),
                ),
            }
            at = start;
        }
        ids.push(self.begin);
        ids.reverse();
        ids.truncate(limit.saturating_sub(1).max(1));
        ids.push(self.end);
        ids
    }
}

/// The byte a piece like `<0x0A>` stands for.
fn byte_piece(piece: &str) -> Option<u8> {
    let digits = piece.strip_prefix("<0x")?.strip_suffix('>')?;
    u8::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tokenizer() -> Tokenizer {
        let mut vocabulary = vec![
            json!(["<unk>", 0.0]),
            json!(["<s>", 0.0]),
            json!(["</s>", 0.0]),
        ];
        vocabulary.extend((0..=255u8).map(|byte| json!([format!("<0x{byte:02X}>"), 0.0])));
        for (piece, score) in [
            ("▁", -2.0),
            ("検", -6.0),
            ("索", -6.0),
            ("検索", -5.0),
            ("a", -3.0),
            ("b", -3.0),
            ("ab", -7.0),
        ] {
            vocabulary.push(json!([piece, score]));
        }
        let marks: Vec<_> = ["<unk>", "<s>", "</s>"]
            .map(|mark| json!({"content": mark}))
            .to_vec();
        let json = json!({
            "model": {"type": "Unigram", "vocab": vocabulary},
            "added_tokens": marks,
        });
        Tokenizer::read(json.to_string().as_bytes()).unwrap()
    }

    const PIECES: u32 = 3 + 256;

    #[test]
    fn the_most_likely_split_wins_whatever_its_length() {
        let tokenizer = tokenizer();
        // One piece beats two; two beat one that is less likely.
        assert_eq!(
            tokenizer.encode("検索 ab", 100),
            [1, PIECES + 3, PIECES, PIECES + 4, PIECES + 5, 2]
        );
        assert_eq!(tokenizer.encode("", 100), [1, 2]);
    }

    #[test]
    fn what_no_piece_covers_is_its_bytes() {
        let crab = "🦀".bytes().map(|byte| u32::from(byte) + 3);
        let expected: Vec<u32> = [1, PIECES + 4].into_iter().chain(crab).chain([2]).collect();
        assert_eq!(tokenizer().encode("a🦀", 100), expected);
        // A mark typed in a text is text.
        assert_eq!(
            tokenizer().encode("<s>", 100),
            [1, 3 + 60, 3 + 115, 3 + 62, 2]
        );
    }

    #[test]
    fn a_long_text_is_cut_and_still_closed() {
        let tokenizer = tokenizer();
        let long = "検索".repeat(10_000);
        let ids = tokenizer.encode(&long, 8);
        assert_eq!(ids.len(), 8);
        assert_eq!((ids[0], ids[1], ids[7]), (1, PIECES + 3, 2));
    }
}
