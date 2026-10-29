use std::path::Path;

use anyhow::bail;

use crate::config::resolve;

/// Resolve a model path and check it exists, so a misconfiguration names the file instead of
/// surfacing as an opaque native-library failure.
pub fn model_file(models_dir: &Path, p: &Path) -> anyhow::Result<String> {
    let full = resolve(models_dir, p);
    if !full.exists() {
        bail!("model file not found: {}", full.display());
    }
    Ok(full.to_string_lossy().into_owned())
}
