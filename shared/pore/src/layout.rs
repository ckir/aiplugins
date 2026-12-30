// Copyright 2026 Costas Kirgoussios
// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
//
// Source-available software. It is NOT open source.
// Licensed under the PolyForm Noncommercial License 1.0.0 (LICENSE) together
// with the additional terms in LICENSE-ADDENDUM (evaluation grant,
// anti-circumvention). See both files at the repository root.

//! Where things live on disk (spec 6.3): file-index caches under
//! `<cache base>/pore/caches`, collections and locks under `<data base>/pore`.
//! All three are created private and canonicalized, and a layout in which the
//! caches directory overlaps either of the others is refused, so no cache path
//! can reach a collection.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Code, PoreError, Result};

/// The marker file in every cache directory.
pub const MARKER_FILE: &str = "pore_cache.json";

/// The resolved storage directories.
#[derive(Debug, Clone)]
pub struct Layout {
    pub caches: PathBuf,
    pub collections: PathBuf,
    pub locks: PathBuf,
}

impl Layout {
    /// Create (mode `0700` on Unix) and canonicalize the three directories.
    ///
    /// Fails with `bad_argument` when the caches directory equals, contains or
    /// lies inside the collections or the locks directory. The same base for
    /// both is accepted: the leaf names differ, so the directories are siblings.
    /// The directories are created before the check, because only existing
    /// paths can be resolved through symlinks.
    pub fn new(cache_base: &Path, data_base: &Path) -> Result<Layout> {
        let caches = prepare(&cache_base.join("pore").join("caches"))?;
        let collections = prepare(&data_base.join("pore").join("collections"))?;
        let locks = prepare(&data_base.join("pore").join("locks"))?;
        for (name, other) in [("collections", &collections), ("locks", &locks)] {
            if overlaps(&caches, other) {
                return Err(PoreError::new(
                    Code::BadArgument,
                    format!(
                        "the storage configuration is at fault, not this call: the cache \
                         directory {} equals, contains or lies inside the {name} directory {}",
                        caches.display(),
                        other.display()
                    ),
                ));
            }
        }
        Ok(Layout {
            caches,
            collections,
            locks,
        })
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Create `path` and its missing parents private to the user, then resolve it.
fn prepare(path: &Path) -> Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .and_then(|()| std::fs::canonicalize(path))
        .map_err(|e| PoreError::new(Code::Internal, format!("{}: {e}", path.display())))
}

/// The bytes of an OS string, for hashing.
fn os_bytes(s: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        s.as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        s.encode_wide().flat_map(u16::to_le_bytes).collect()
    }
}

fn feed(hasher: &mut Sha256, bytes: &[u8]) {
    // A length prefix, so no two field layouts hash the same bytes.
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// The directory name of a cache: the first 32 hex characters of a SHA-256 over
/// the root, the directory, the language and the glob list.
pub fn cache_key(root: &Path, dir: &Path, language: &str, glob: &[String]) -> String {
    let mut hasher = Sha256::new();
    feed(&mut hasher, &os_bytes(root.as_os_str()));
    feed(&mut hasher, &os_bytes(dir.as_os_str()));
    feed(&mut hasher, language.as_bytes());
    hasher.update((glob.len() as u64).to_le_bytes());
    for pattern in glob {
        feed(&mut hasher, pattern.as_bytes());
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in digest.iter().take(16) {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// What a cache directory records about itself, stored as [`MARKER_FILE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub schema_version: u32,
    pub root: PathBuf,
    pub dir: PathBuf,
    pub language: String,
    pub glob: Vec<String>,
}
