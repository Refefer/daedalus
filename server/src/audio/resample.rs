use sherpa_onnx::LinearResampler;

/// Convert mono `pcm` from one sample rate to another (identity when equal).
pub fn resample(pcm: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || pcm.is_empty() {
        return pcm.to_vec();
    }
    let r = LinearResampler::create(from as i32, to as i32).expect("resampler for positive sample rates");
    r.resample(pcm, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_length_by_the_rate_ratio() {
        let pcm = vec![0.0f32; 24_000];
        let out = resample(&pcm, 24_000, 16_000);
        assert!((out.len() as i64 - 16_000).abs() < 50, "{}", out.len());
        assert_eq!(resample(&pcm, 16_000, 16_000).len(), 24_000);
    }
}
