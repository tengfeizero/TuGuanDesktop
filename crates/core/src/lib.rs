pub mod crypto;
pub mod error;
pub mod meta;
pub mod repo;
pub mod vault;

pub use crypto::KEY_LEN;
pub use error::{Error, Result};
pub use meta::ImageMeta;
pub use repo::{decode_rgba, Decoded, ImportOutcome, Repository};
pub use vault::{
    clear_local_key, has_local_key, load_local_key, local_key_path, save_local_key, KdfConfig,
    Vault, MIN_PASSWORD_LEN,
};
