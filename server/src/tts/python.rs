use anyhow::bail;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use super::{Speech, SynthesisOptions, TextToSpeech, VoiceCatalog, VoiceChoice};
use crate::config::PythonBackend;
use crate::python::{attach, i16_le_to_f32, instantiate};

pub struct PythonTts {
    obj: Py<PyAny>,
    sample_rate: u32,
    voices: VoiceCatalog,
}

impl PythonTts {
    pub fn new(cfg: &PythonBackend) -> anyhow::Result<Self> {
        let obj = instantiate(cfg)?;
        let (sample_rate, voices) = attach(|py| {
            let bound = obj.bind(py);
            let rate = bound.getattr("sample_rate")?.extract::<u32>()?;
            // An optional `voices` list lets requests be validated before they reach Python.
            let voices = match bound.getattr("voices") {
                Ok(v) if !v.is_none() => VoiceCatalog::Known(v.extract::<Vec<String>>()?),
                _ => VoiceCatalog::PassThrough,
            };
            Ok((rate, voices))
        })?;
        if sample_rate == 0 {
            bail!("{}.{}.sample_rate must be positive", cfg.module, cfg.class);
        }
        Ok(Self { obj, sample_rate, voices })
    }
}

impl TextToSpeech for PythonTts {
    fn voices(&self) -> VoiceCatalog {
        self.voices.clone()
    }

    fn synthesize(&mut self, text: &str, options: &SynthesisOptions) -> anyhow::Result<Speech> {
        let bytes = attach(|py| {
            // Keyword arguments are only passed when set, so `synthesize(self, text)` keeps working.
            let kwargs = PyDict::new(py);
            if let VoiceChoice::Named(voice) = &options.voice {
                kwargs.set_item("voice", voice)?;
            }
            if let Some(speed) = options.speed {
                kwargs.set_item("speed", speed.get())?;
            }
            self.obj.bind(py).call_method("synthesize", (text,), Some(&kwargs))?.extract::<Vec<u8>>()
        })?;
        Ok(Speech { samples: i16_le_to_f32(&bytes), sample_rate: self.sample_rate })
    }
}
