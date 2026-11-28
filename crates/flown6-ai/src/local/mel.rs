//! Mel filter bank of Whisper: `librosa.filters.mel(sr=16000, n_fft=400, n_mels=80|128)` with the
//! Slaney scale and Slaney normalisation, as rows of 201 frequency bins (the layout that
//! `candle_transformers::models::whisper::audio::pcm_to_mel` expects).

const SR: f64 = 16_000.0;
const N_FFT: usize = 400;

fn hz_to_mel(hz: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    let min_log_mel = min_log_hz / f_sp;
    let logstep = (6.4f64).ln() / 27.0;
    if hz >= min_log_hz {
        min_log_mel + (hz / min_log_hz).ln() / logstep
    } else {
        hz / f_sp
    }
}

fn mel_to_hz(mel: f64) -> f64 {
    let f_sp = 200.0 / 3.0;
    let min_log_hz = 1000.0;
    let min_log_mel = min_log_hz / f_sp;
    let logstep = (6.4f64).ln() / 27.0;
    if mel >= min_log_mel {
        min_log_hz * (logstep * (mel - min_log_mel)).exp()
    } else {
        f_sp * mel
    }
}

/// Filters as `n_mels × 201` values, row by row.
pub fn filters(n_mels: usize) -> Vec<f32> {
    let n_freqs = N_FFT / 2 + 1;
    let fftfreqs: Vec<f64> = (0..n_freqs)
        .map(|i| i as f64 * (SR / 2.0) / (n_freqs - 1) as f64)
        .collect();
    let (mmin, mmax) = (hz_to_mel(0.0), hz_to_mel(SR / 2.0));
    let mel_f: Vec<f64> = (0..n_mels + 2)
        .map(|i| mel_to_hz(mmin + (mmax - mmin) * i as f64 / (n_mels + 1) as f64))
        .collect();
    let fdiff: Vec<f64> = mel_f.windows(2).map(|w| w[1] - w[0]).collect();
    let mut out = vec![0f32; n_mels * n_freqs];
    for i in 0..n_mels {
        let enorm = 2.0 / (mel_f[i + 2] - mel_f[i]);
        for (k, &f) in fftfreqs.iter().enumerate() {
            let lower = (f - mel_f[i]) / fdiff[i];
            let upper = (mel_f[i + 2] - f) / fdiff[i + 1];
            let w = lower.min(upper).max(0.0);
            out[i * n_freqs + k] = (w * enorm) as f32;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn matches_librosa_reference_values() {
        // Reference: librosa 0.10 `filters.mel(sr=16000, n_fft=400, n_mels=80)`.
        let f = super::filters(80);
        assert_eq!(f.len(), 80 * 201);
        // Row 0 peaks at bin 1 (librosa: 0.02486259), row 79 ends at the last bins.
        assert!((f[1] - 0.024_862_59).abs() < 1e-5, "{}", f[1]);
        assert_eq!(f[0], 0.0);
        let last_row = &f[79 * 201..];
        assert!(last_row[200] == 0.0 && last_row.iter().any(|&v| v > 0.0));
        // Every row is a triangle: non-negative, one contiguous non-zero range.
        for r in 0..80 {
            let row = &f[r * 201..(r + 1) * 201];
            assert!(row.iter().all(|&v| v >= 0.0));
            let nz: Vec<usize> = (0..201).filter(|&k| row[k] > 0.0).collect();
            assert!(!nz.is_empty(), "row {r}");
            assert_eq!(nz.len(), nz[nz.len() - 1] - nz[0] + 1, "row {r}");
        }
        assert_eq!(super::filters(128).len(), 128 * 201);
    }
}
