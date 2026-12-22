use std::borrow::Cow;
use std::time::{Duration, Instant};

use ironrdp_rdpsnd::client::{Clock, RdpsndClientHandler};
use ironrdp_rdpsnd::pdu::{AudioFormat, AudioFormatFlags, PitchPdu, VolumePdu, WaveFormat};
use ironrdp_rdpsnd_native::cpal::{PlaybackConfig, RdpsndBackend};

/// Playback jitter buffer target sized above Windows MS-ADPCM (~186 ms) burst intervals.
pub const PLAYBACK_LATENCY: Duration = Duration::from_millis(250);

/// Returns a monotonic clock for RDPSND `WaveConfirm` latency reporting.
pub fn monotonic_clock() -> Clock {
    let start = Instant::now();
    Box::new(move || start.elapsed())
}

fn is_playable_pcm16(format: &AudioFormat) -> bool {
    format.format == WaveFormat::PCM
        && format.bits_per_sample == 16
        && (1..=8).contains(&format.n_channels)
        && (8_000..=192_000).contains(&format.n_samples_per_sec)
}

/// Prefers 16-bit PCM (stereo first, highest sample rate first) over compressed
/// fallback formats such as 4-bit mono MS-ADPCM. Falls back to `fallback` only
/// when the server offers no playable 16-bit PCM format.
pub fn select_preferred_playback_formats<F>(
    server_formats: &[AudioFormat],
    fallback: F,
) -> Vec<AudioFormat>
where
    F: FnOnce(&[AudioFormat]) -> Vec<AudioFormat>,
{
    let mut pcm: Vec<AudioFormat> = server_formats
        .iter()
        .filter(|f| is_playable_pcm16(f))
        .cloned()
        .collect();

    if pcm.is_empty() {
        return fallback(server_formats);
    }

    pcm.sort_by_key(|f| {
        (
            f.n_channels != 2,
            std::cmp::Reverse(f.n_channels),
            std::cmp::Reverse(f.n_samples_per_sec),
        )
    });
    pcm
}

/// Wrapper around [`RdpsndBackend`] that avoids macOS CoreAudio's `SampleFormat::I16`
/// config mismatch fallback (which lets Windows downgrade to 4-bit mono ADPCM) and
/// uses a larger playback jitter buffer.
#[derive(Debug)]
pub struct PreferredRdpsndBackend {
    inner: RdpsndBackend,
}

impl PreferredRdpsndBackend {
    pub fn new() -> Self {
        let config = PlaybackConfig {
            latency: PLAYBACK_LATENCY,
            ..PlaybackConfig::default()
        };
        Self {
            inner: RdpsndBackend::with_config(config),
        }
    }
}

impl Default for PreferredRdpsndBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl RdpsndClientHandler for PreferredRdpsndBackend {
    fn get_flags(&self) -> AudioFormatFlags {
        self.inner.get_flags()
    }

    fn get_formats(&self) -> &[AudioFormat] {
        self.inner.get_formats()
    }

    fn choose_formats(&self, server_formats: &[AudioFormat]) -> Vec<AudioFormat> {
        select_preferred_playback_formats(server_formats, |fmts| self.inner.choose_formats(fmts))
    }

    fn wave(&mut self, format: &AudioFormat, ts: u32, data: Cow<'_, [u8]>) {
        self.inner.wave(format, ts, data);
    }

    fn playback_latency(&self) -> Duration {
        self.inner.playback_latency()
    }

    fn set_volume(&mut self, volume: VolumePdu) {
        self.inner.set_volume(volume);
    }

    fn set_pitch(&mut self, pitch: PitchPdu) {
        self.inner.set_pitch(pitch);
    }

    fn close(&mut self) {
        self.inner.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(format: WaveFormat, channels: u16, sample_rate: u32, bits: u16) -> AudioFormat {
        AudioFormat {
            format,
            n_channels: channels,
            n_samples_per_sec: sample_rate,
            n_avg_bytes_per_sec: sample_rate * u32::from(channels) * u32::from(bits) / 8,
            n_block_align: channels * (bits / 8).max(1),
            bits_per_sample: bits,
            data: None,
        }
    }

    #[test]
    fn test_prefers_pcm_over_adpcm_and_skips_fallback() {
        let offered = vec![
            fmt(WaveFormat::ADPCM, 1, 44100, 4),
            fmt(WaveFormat::PCM, 2, 44100, 16),
            fmt(WaveFormat::ALAW, 2, 22050, 8),
        ];

        let mut fallback_called = false;
        let chosen = select_preferred_playback_formats(&offered, |_| {
            fallback_called = true;
            Vec::new()
        });

        assert!(!fallback_called);
        assert_eq!(chosen.len(), 1);
        assert_eq!(chosen[0].format, WaveFormat::PCM);
        assert_eq!(chosen[0].n_channels, 2);
        assert_eq!(chosen[0].bits_per_sample, 16);
    }

    #[test]
    fn test_orders_stereo_pcm_before_mono() {
        let offered = vec![
            fmt(WaveFormat::PCM, 1, 44100, 16),
            fmt(WaveFormat::PCM, 2, 44100, 16),
            fmt(WaveFormat::PCM, 2, 48000, 16),
            fmt(WaveFormat::PCM, 2, 44100, 8),
        ];

        let chosen = select_preferred_playback_formats(&offered, |_| Vec::new());
        assert_eq!(chosen.len(), 3);
        assert_eq!((chosen[0].n_channels, chosen[0].n_samples_per_sec), (2, 48000));
        assert_eq!((chosen[1].n_channels, chosen[1].n_samples_per_sec), (2, 44100));
        assert_eq!((chosen[2].n_channels, chosen[2].n_samples_per_sec), (1, 44100));
    }

    #[test]
    fn test_falls_back_when_no_pcm_offered() {
        let offered = vec![fmt(WaveFormat::ADPCM, 1, 44100, 4)];

        let mut fallback_called = false;
        let chosen = select_preferred_playback_formats(&offered, |fmts| {
            fallback_called = true;
            fmts.to_vec()
        });

        assert!(fallback_called);
        assert_eq!(chosen, offered);
    }
}
