//! Shared plumbing for Python-backed engines (cargo feature `python`).

use anyhow::anyhow;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule};

use crate::config::PythonBackend;

/// Run `f` with the interpreter attached, turning Python exceptions into errors that carry the
/// formatted traceback.
pub fn attach<T>(f: impl for<'py> FnOnce(Python<'py>) -> PyResult<T>) -> anyhow::Result<T> {
    Python::attach(|py| {
        f(py).map_err(|e| {
            let trace = e.traceback(py).and_then(|t| t.format().ok()).unwrap_or_default();
            anyhow!("{trace}{e}")
        })
    })
}

/// Import the configured module and instantiate its class with `options` as kwargs.
pub fn instantiate(cfg: &PythonBackend) -> anyhow::Result<Py<PyAny>> {
    let options = serde_json::to_string(&cfg.options)?;
    attach(|py| {
        let path = PyModule::import(py, "sys")?.getattr("path")?;
        for p in cfg.python_path.iter().rev() {
            path.call_method1("insert", (0, p.to_string_lossy().as_ref()))?;
        }
        let class = PyModule::import(py, cfg.module.as_str())?.getattr(cfg.class.as_str())?;
        let kwargs: Bound<'_, PyDict> = PyModule::import(py, "json")?.call_method1("loads", (options,))?.extract()?;
        Ok(class.call((), Some(&kwargs))?.unbind())
    })
}

pub fn f32_to_i16_le(pcm: &[f32]) -> Vec<u8> {
    pcm.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).to_le_bytes()).collect()
}

pub fn i16_le_to_f32(bytes: &[u8]) -> Vec<f32> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect()
}
