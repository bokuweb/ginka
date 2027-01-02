//! Texts as vectors that lie close together when the texts mean something
//! similar, computed on this machine's CPU.
//!
//! The model is [ruri-v3-30m](https://huggingface.co/cl-nagoya/ruri-v3-30m):
//! Japanese first, and able to match a Japanese question with English text and
//! source code. Its files are not part of Ginka; the caller brings them.
//!
//! It is written out here rather than run by an inference library. It is ten
//! small layers of one shape, and its only heavy operation is a product of
//! matrices ([`gemm`]); a runtime would be a native library to ship and sign,
//! or some hundred crates. A crate of its own so that a development build can
//! optimise it, which a model needs to be usable at all.

mod model;
mod tokenizer;

use anyhow::{Context as _, Result};
use std::path::Path;

pub use model::Model;
pub use tokenizer::Tokenizer;

/// The files of a model, in the directory [`Embedder::open`] is given.
pub const FILES: [&str; 3] = ["config.json", "tokenizer.json", "model.safetensors"];

/// What a text is for, which the model is told in front of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A question to find texts with.
    Query,
    /// A text to be found.
    Document,
}

impl Role {
    /// The words the model was trained to see.
    fn prefix(self) -> &'static str {
        match self {
            Self::Query => "検索クエリ: ",
            Self::Document => "検索文書: ",
        }
    }
}

/// A model and its tokenizer, ready to use from several threads.
pub struct Embedder {
    tokenizer: Tokenizer,
    model: Model,
}

impl Embedder {
    /// Read the model kept in `directory`.
    pub fn open(directory: &Path) -> Result<Self> {
        let read = |name: &str| {
            let path = directory.join(name);
            std::fs::read(&path).with_context(|| format!("reading {}", path.display()))
        };
        let [config, tokenizer, weights] = FILES;
        Ok(Self {
            tokenizer: Tokenizer::read(&read(tokenizer)?)?,
            model: Model::read(&read(config)?, &read(weights)?)?,
        })
    }

    /// The vector of `text`, of length one, from its first `limit` tokens.
    pub fn embed(&self, role: Role, text: &str, limit: usize) -> Vec<f32> {
        let text = format!("{}{text}", role.prefix());
        self.model.embed(&self.tokenizer.encode(&text, limit))
    }
}
