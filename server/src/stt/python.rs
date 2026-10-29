use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use super::{SpeechToText, TranscribeOptions};
use crate::config::PythonBackend;
use crate::python::{attach, f32_to_i16_le, instantiate};

pub struct PythonStt {
    obj: Py<PyAny>,
}

impl PythonStt {
    pub fn new(cfg: &PythonBackend) -> anyhow::Result<Self> {
        Ok(Self { obj: instantiate(cfg)? })
    }
}

impl SpeechToText for PythonStt {
    fn transcribe(&mut self, pcm: &[f32], sample_rate: u32, options: &TranscribeOptions) -> anyhow::Result<String> {
        let bytes = f32_to_i16_le(pcm);
        attach(|py| {
            // Only passed when set, so `transcribe(self, pcm, sample_rate)` keeps working.
            let kwargs = PyDict::new(py);
            if let Some(language) = &options.language {
                kwargs.set_item("language", language)?;
            }
            self.obj
                .bind(py)
                .call_method("transcribe", (PyBytes::new(py, &bytes), sample_rate), Some(&kwargs))?
                .extract::<String>()
        })
    }
}
