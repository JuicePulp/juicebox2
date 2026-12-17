use sha2::{Digest, Sha256};

// These helpers live in juiceutils now; keep the storage-facing names working.
pub use juiceutils::ids::is_valid_id_component as valid_component;
pub use juiceutils::mime::guess_mime;
pub use juiceutils::text::{extract_extension, safe_extension};

#[must_use]
pub fn capability_hash(capability: &str) -> String {
    hex::encode(Sha256::digest(capability.as_bytes()))
}
