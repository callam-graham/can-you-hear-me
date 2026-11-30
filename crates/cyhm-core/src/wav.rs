//! Just enough WAV parsing to measure a clip's length and loudness.
//!
//! Recorders that are interrupted (as `pw-record` is on SIGINT) can leave a
//! zero or oversized data length in the header, so the data chunk is taken to
//! run to the end of the file whenever its claimed size does not fit.

/// The parts of a WAV file this module needs.
struct Wav<'a> {
    /// 1 for integer PCM, 0xFFFE for `WAVE_FORMAT_EXTENSIBLE`.
    format: u16,
    channels: u16,
    sample_rate: u32,
    byte_rate: u32,
    bits: u16,
    data: &'a [u8],
}

const PCM: u16 = 1;
const EXTENSIBLE: u16 = 0xFFFE;

fn parse(bytes: &[u8]) -> Option<Wav<'_>> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let mut fmt = None;
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let id = &bytes[offset..offset + 4];
        let size = u32_at(offset + 4)? as usize;
        let body = offset + 8;
        match id {
            b"fmt " if body + 16 <= bytes.len() => {
                fmt = Some((
                    u16_at(body)?,
                    u16_at(body + 2)?,
                    u32_at(body + 4)?,
                    u32_at(body + 8)?,
                    u16_at(body + 14)?,
                ));
            }
            b"data" => {
                let (format, channels, sample_rate, byte_rate, bits) = fmt?;
                let available = bytes.len() - body;
                let length = if size == 0 || size > available { available } else { size };
                return Some(Wav {
                    format,
                    channels,
                    sample_rate,
                    byte_rate,
                    bits,
                    data: &bytes[body..body + length],
                });
            }
            _ => {}
        }
        offset = body.checked_add(size)?.checked_add(size & 1)?;
    }
    None
}

/// Length of a WAV clip in seconds, or `None` if `bytes` is not a WAV file.
pub fn seconds(bytes: &[u8]) -> Option<f32> {
    let wav = parse(bytes)?;
    (wav.byte_rate > 0).then(|| wav.data.len() as f32 / wav.byte_rate as f32)
}

/// How loud a clip is, in dBFS (0 is full scale, digital silence is -inf).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    /// RMS of the loudest 50 ms window. A short word in a long silence still
    /// registers, where the RMS of the whole clip would drown it.
    pub loudest_dbfs: f32,
    /// The largest single sample. Only informative: one click can set it.
    pub peak_dbfs: f32,
}

const WINDOW_SECONDS: f32 = 0.05;

/// Loudness of a 16-bit PCM WAV, or `None` for anything else.
pub fn level(bytes: &[u8]) -> Option<Level> {
    let wav = parse(bytes)?;
    if !matches!(wav.format, PCM | EXTENSIBLE) || wav.bits != 16 || wav.channels == 0 {
        return None;
    }
    // Channels are interleaved; mixing them into one window is fine for a loudness gate.
    let window = ((wav.sample_rate as f32 * WINDOW_SECONDS) as usize * wav.channels as usize).max(1);
    let samples: Vec<f32> =
        wav.data.as_chunks::<2>().0.iter().map(|pair| i16::from_le_bytes(*pair) as f32 / 32768.0).collect();
    let peak = samples.iter().fold(0f32, |peak, sample| peak.max(sample.abs()));
    let loudest = samples
        .chunks(window)
        .map(|chunk| (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len() as f32).sqrt())
        .fold(0f32, f32::max);
    Some(Level { loudest_dbfs: dbfs(loudest), peak_dbfs: dbfs(peak) })
}

fn dbfs(amplitude: f32) -> f32 {
    20.0 * amplitude.log10()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A 16 kHz mono 16-bit WAV holding `samples`, with the data length as given.
    pub fn wav_with_length(samples: &[i16], claimed_len: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF\0\0\0\0WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(PCM.to_le_bytes());
        bytes.extend(1u16.to_le_bytes()); // mono
        bytes.extend(16000u32.to_le_bytes());
        bytes.extend(32000u32.to_le_bytes()); // byte rate
        bytes.extend(2u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(claimed_len.to_le_bytes());
        for sample in samples {
            bytes.extend(sample.to_le_bytes());
        }
        bytes
    }

    pub fn wav(samples: &[i16]) -> Vec<u8> {
        wav_with_length(samples, samples.len() as u32 * 2)
    }

    /// A 440 Hz sine at `dbfs`, `seconds` long.
    pub fn tone(dbfs: f32, seconds: f32) -> Vec<i16> {
        let amplitude = 10f32.powf(dbfs / 20.0) * std::f32::consts::SQRT_2 * 32767.0;
        (0..(16000.0 * seconds) as usize)
            .map(|i| (amplitude * (i as f32 * 440.0 * std::f32::consts::TAU / 16000.0).sin()) as i16)
            .collect()
    }

    /// Deterministic white noise with peaks of about `peak` (in sample units).
    pub fn noise(peak: i16, seconds: f32) -> Vec<i16> {
        let mut state = 0x2545_F491u32;
        (0..(16000.0 * seconds) as usize)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                ((state % (2 * peak as u32 + 1)) as i32 - peak as i32) as i16
            })
            .collect()
    }

    #[test]
    fn measures_length() {
        assert_eq!(seconds(&wav(&vec![0; 32000])), Some(2.0));
    }

    #[test]
    fn tolerates_unfinalised_headers() {
        let samples = vec![0; 8000];
        assert_eq!(seconds(&wav_with_length(&samples, 0)), Some(0.5));
        assert_eq!(seconds(&wav_with_length(&samples, u32::MAX)), Some(0.5));
        assert!(level(&wav_with_length(&samples, u32::MAX)).is_some());
    }

    #[test]
    fn rejects_other_formats() {
        assert_eq!(seconds(b"OggS not a wav file at all"), None);
        assert_eq!(level(b"OggS not a wav file at all"), None);
        let mut float = wav(&[0; 100]);
        float[20] = 3; // IEEE float
        assert_eq!(level(&float), None);
    }

    #[test]
    fn digital_silence_is_minus_infinity() {
        let level = level(&wav(&vec![0; 16000])).unwrap();
        assert_eq!(level.loudest_dbfs, f32::NEG_INFINITY);
        assert_eq!(level.peak_dbfs, f32::NEG_INFINITY);
    }

    #[test]
    fn low_noise_is_quiet() {
        // ±10 of 32768 is about -70 dBFS peak.
        let level = level(&wav(&noise(10, 1.0))).unwrap();
        assert!(level.loudest_dbfs < -70.0, "{level:?}");
    }

    #[test]
    fn tone_level_matches() {
        let level = level(&wav(&tone(-20.0, 1.0))).unwrap();
        assert!((level.loudest_dbfs + 20.0).abs() < 0.2, "{level:?}");
        assert!((level.peak_dbfs + 17.0).abs() < 0.2, "{level:?}");
    }

    #[test]
    fn short_tone_in_long_silence_counts() {
        let mut samples = vec![0; 24000];
        samples.extend(tone(-30.0, 0.1));
        samples.extend(vec![0; 24000]);
        let level = level(&wav(&samples)).unwrap();
        assert!(level.loudest_dbfs > -31.0, "{level:?}");
    }
}
