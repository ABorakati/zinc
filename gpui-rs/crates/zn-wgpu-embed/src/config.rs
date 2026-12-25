//! ModernBERT architecture configuration matching Hugging Face `config.json`.

use std::path::Path;

use serde::Deserialize;

use crate::{EmbedError, EmbedResult};

/// Configuration for a `ModernBertModel` checkpoint (e.g. `hotchpotch/bekko-embedding-v1-a8m`).
#[derive(Debug, Clone, Deserialize)]
pub struct ModernBertConfig {
    #[serde(default = "default_vocab_size")]
    pub vocab_size: usize,
    #[serde(default = "default_hidden_size")]
    pub hidden_size: usize,
    #[serde(default = "default_intermediate_size")]
    pub intermediate_size: usize,
    #[serde(default = "default_num_hidden_layers")]
    pub num_hidden_layers: usize,
    #[serde(default = "default_num_attention_heads")]
    pub num_attention_heads: usize,
    #[serde(default = "default_max_position_embeddings")]
    pub max_position_embeddings: usize,
    #[serde(default = "default_norm_eps")]
    pub norm_eps: f32,
    #[serde(default = "default_global_attn_every_n_layers")]
    pub global_attn_every_n_layers: usize,
    #[serde(default = "default_local_attention")]
    pub local_attention: usize,
    #[serde(default = "default_rope_theta")]
    pub global_rope_theta: f32,
    #[serde(default)]
    pub local_rope_theta: Option<f32>,
    #[serde(default)]
    pub norm_bias: bool,
    #[serde(default)]
    pub attention_bias: bool,
    #[serde(default)]
    pub mlp_bias: bool,
}

fn default_vocab_size() -> usize {
    256_000
}
fn default_hidden_size() -> usize {
    384
}
fn default_intermediate_size() -> usize {
    1_152
}
fn default_num_hidden_layers() -> usize {
    4
}
fn default_num_attention_heads() -> usize {
    6
}
fn default_max_position_embeddings() -> usize {
    8_192
}
fn default_norm_eps() -> f32 {
    1e-5
}
fn default_global_attn_every_n_layers() -> usize {
    3
}
fn default_local_attention() -> usize {
    128
}
fn default_rope_theta() -> f32 {
    160_000.0
}

impl Default for ModernBertConfig {
    /// Exact defaults for `hotchpotch/bekko-embedding-v1-a8m`.
    fn default() -> Self {
        Self {
            vocab_size: default_vocab_size(),
            hidden_size: default_hidden_size(),
            intermediate_size: default_intermediate_size(),
            num_hidden_layers: default_num_hidden_layers(),
            num_attention_heads: default_num_attention_heads(),
            max_position_embeddings: default_max_position_embeddings(),
            norm_eps: default_norm_eps(),
            global_attn_every_n_layers: default_global_attn_every_n_layers(),
            local_attention: default_local_attention(),
            global_rope_theta: default_rope_theta(),
            local_rope_theta: Some(default_rope_theta()),
            norm_bias: false,
            attention_bias: false,
            mlp_bias: false,
        }
    }
}

impl ModernBertConfig {
    /// Load `config.json` from disk, or fall back to [`Self::default`] if absent.
    pub fn from_json_file(path: &Path) -> EmbedResult<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| EmbedError::Io(format!("read {}: {e}", path.display())))?;
        Self::from_json_str(&text)
    }

    /// Parse `config.json` text and validate all structural invariants.
    pub fn from_json_str(json: &str) -> EmbedResult<Self> {
        let cfg: Self = serde_json::from_str(json)
            .map_err(|e| EmbedError::InvalidModel(format!("parse config.json: {e}")))?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validate structural invariants required by both the WGSL and CPU kernels.
    pub fn validate(&self) -> EmbedResult<()> {
        if self.vocab_size == 0
            || self.hidden_size == 0
            || self.intermediate_size == 0
            || self.num_hidden_layers == 0
            || self.num_attention_heads == 0
        {
            return Err(EmbedError::InvalidModel(
                "ModernBERT dimensions must all be non-zero".to_owned(),
            ));
        }
        if !self.hidden_size.is_multiple_of(self.num_attention_heads) {
            return Err(EmbedError::InvalidModel(format!(
                "hidden_size ({}) must be divisible by num_attention_heads ({})",
                self.hidden_size, self.num_attention_heads
            )));
        }
        let head_dim = self.head_dim();
        if !head_dim.is_multiple_of(2) || head_dim > 256 {
            return Err(EmbedError::InvalidModel(format!(
                "head_dim ({head_dim}) must be even and <= 256"
            )));
        }
        if self.norm_bias || self.attention_bias || self.mlp_bias {
            return Err(EmbedError::InvalidModel(
                "ModernBERT runner currently expects norm_bias=false, attention_bias=false, mlp_bias=false"
                    .to_owned(),
            ));
        }
        if !self.norm_eps.is_finite() || self.norm_eps <= 0.0 {
            return Err(EmbedError::InvalidModel(format!(
                "invalid norm_eps: {}",
                self.norm_eps
            )));
        }
        if !self.global_rope_theta.is_finite() || self.global_rope_theta <= 0.0 {
            return Err(EmbedError::InvalidModel(format!(
                "invalid global_rope_theta: {}",
                self.global_rope_theta
            )));
        }
        Ok(())
    }

    #[inline]
    pub fn head_dim(&self) -> usize {
        self.hidden_size / self.num_attention_heads
    }

    #[inline]
    pub fn is_global_layer(&self, layer_idx: usize) -> bool {
        self.global_attn_every_n_layers == 0
            || layer_idx.is_multiple_of(self.global_attn_every_n_layers)
    }

    #[inline]
    pub fn half_window(&self) -> usize {
        self.local_attention / 2
    }

    #[inline]
    pub fn layer_rope_theta(&self, layer_idx: usize) -> f32 {
        if self.is_global_layer(layer_idx) {
            self.global_rope_theta
        } else {
            self.local_rope_theta.unwrap_or(self.global_rope_theta)
        }
    }
}
