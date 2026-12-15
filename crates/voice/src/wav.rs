//! A WAV file as an audio source.

use std::path::{Path, PathBuf};

use futures_util::stream;
use vsa_types::{AudioChunk, AudioError, AudioSource, AudioStream};

/// Length of each chunk the source yields.
const CHUNK_MS: u32 = 20;

/// Plays a 16-bit PCM WAV file (mono or multi-channel) as 20 ms mono chunks,
/// as fast as the consumer pulls them. Channels are averaged into one.
///
/// The file is read and checked in `start`, so a bad file is an error there
/// and not a silent empty stream.
#[derive(Clone, Debug)]
pub struct WavFileSource {
    path: PathBuf,
    name: String,
}

impl WavFileSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let name = format!(
            "wav:{}",
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        Self { path, name }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl AudioSource for WavFileSource {
    fn name(&self) -> &str {
        &self.name
    }

    fn start(self: Box<Self>) -> Result<AudioStream, AudioError> {
        let bytes = std::fs::read(&self.path)
            .map_err(|e| AudioError::Failed(format!("cannot read {}: {e}", self.name)))?;
        let (pcm, rate) = decode_wav(&bytes)?;
        let step = (u64::from(rate) * u64::from(CHUNK_MS) / 1000).max(1) as usize;
        let chunks = Chunks {
            pcm,
            pos: 0,
            step,
            rate,
        };
        Ok(Box::pin(stream::iter(chunks)))
    }
}

struct Chunks {
    pcm: Vec<i16>,
    pos: usize,
    step: usize,
    rate: u32,
}

impl Iterator for Chunks {
    type Item = AudioChunk;

    fn next(&mut self) -> Option<AudioChunk> {
        let rest = self.pcm.get(self.pos..)?;
        if rest.is_empty() {
            return None;
        }
        let n = rest.len().min(self.step);
        let pcm = rest.get(..n)?.to_vec();
        self.pos += n;
        Some(AudioChunk {
            pcm,
            rate: self.rate,
        })
    }
}

fn le_u16(b: &[u8], at: usize) -> Option<u16> {
    let s = b.get(at..)?.get(..2)?;
    Some(u16::from_le_bytes([*s.first()?, *s.get(1)?]))
}

fn le_u32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..)?.get(..4)?;
    Some(u32::from_le_bytes([
        *s.first()?,
        *s.get(1)?,
        *s.get(2)?,
        *s.get(3)?,
    ]))
}

fn bad(msg: impl Into<String>) -> AudioError {
    AudioError::Failed(msg.into())
}

struct Format {
    channels: usize,
    rate: u32,
}

/// Parse a RIFF/WAVE file into mono PCM16 and its sample rate.
fn decode_wav(b: &[u8]) -> Result<(Vec<i16>, u32), AudioError> {
    if b.get(..4) != Some(b"RIFF") || b.get(8..12) != Some(b"WAVE") {
        return Err(bad("not a WAV file (missing RIFF/WAVE header)"));
    }
    let mut pos = 12usize;
    let mut fmt: Option<Format> = None;
    while let (Some(id), Some(size)) = (b.get(pos..pos + 4), le_u32(b, pos + 4)) {
        let body = pos + 8;
        let size_us = size as usize;
        if id == b"fmt " {
            fmt = Some(parse_fmt(b, body, size_us)?);
        } else if id == b"data" {
            let Some(f) = fmt else {
                return Err(bad("malformed WAV: data chunk before fmt chunk"));
            };
            let avail = b.len().saturating_sub(body);
            // 0xFFFFFFFF is what streaming writers leave when the length is
            // unknown: take everything that is there.
            let len = if size == u32::MAX {
                avail
            } else if size_us > avail {
                return Err(bad(
                    "truncated WAV: audio ends before the declared data length",
                ));
            } else {
                size_us
            };
            let data = b.get(body..body + len).unwrap_or(&[]);
            return Ok((mixdown(data, f.channels), f.rate));
        }
        pos = body.saturating_add(size_us).saturating_add(size_us & 1);
    }
    Err(bad("malformed WAV: no data chunk"))
}

fn parse_fmt(b: &[u8], at: usize, size: usize) -> Result<Format, AudioError> {
    let short = || bad("malformed WAV: fmt chunk too short");
    if size < 16 {
        return Err(short());
    }
    let mut tag = le_u16(b, at).ok_or_else(short)?;
    let channels = le_u16(b, at + 2).ok_or_else(short)?;
    let rate = le_u32(b, at + 4).ok_or_else(short)?;
    let bits = le_u16(b, at + 14).ok_or_else(short)?;
    if tag == 0xFFFE && size >= 26 {
        // WAVE_FORMAT_EXTENSIBLE: the real format tag leads the sub-format GUID.
        tag = le_u16(b, at + 24).ok_or_else(short)?;
    }
    if tag != 1 || bits != 16 {
        return Err(bad(format!(
            "unsupported WAV: only 16-bit PCM is supported (format tag {tag}, {bits} bits per sample)"
        )));
    }
    if channels == 0 || rate == 0 {
        return Err(bad("malformed WAV: zero channels or zero sample rate"));
    }
    Ok(Format {
        channels: usize::from(channels),
        rate,
    })
}

/// Average the channels of interleaved PCM16 little-endian bytes. A trailing
/// partial frame is dropped.
fn mixdown(data: &[u8], channels: usize) -> Vec<i16> {
    let frame = channels * 2;
    data.chunks_exact(frame)
        .map(|f| {
            let sum: i32 = f
                .chunks_exact(2)
                .filter_map(|s| <[u8; 2]>::try_from(s).ok())
                .map(|s| i32::from(i16::from_le_bytes(s)))
                .sum();
            (sum / channels as i32) as i16
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    fn wav_bytes(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data.len() as u32).to_le_bytes());
        b.extend(b"WAVE");
        b.extend(b"fmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(tag.to_le_bytes());
        b.extend(channels.to_le_bytes());
        b.extend(rate.to_le_bytes());
        let align = channels * bits / 8;
        b.extend((rate * u32::from(align)).to_le_bytes());
        b.extend(align.to_le_bytes());
        b.extend(bits.to_le_bytes());
        b.extend(b"data");
        b.extend((data.len() as u32).to_le_bytes());
        b.extend(data);
        b
    }

    fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    struct TempFile(PathBuf);
    impl TempFile {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let dir = std::env::temp_dir().join(format!("vsa-voice-test-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("temp dir");
            let path = dir.join(name);
            std::fs::write(&path, bytes).expect("write wav");
            Self(path)
        }
    }
    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    async fn collect(file: &TempFile) -> Result<Vec<AudioChunk>, AudioError> {
        let stream = Box::new(WavFileSource::new(&file.0)).start()?;
        Ok(stream.collect().await)
    }

    #[tokio::test]
    async fn mono_is_cut_into_20ms_chunks() {
        // 16 kHz: 320 samples per chunk. 800 samples = 320 + 320 + 160.
        let samples: Vec<i16> = (0..800).map(|i| i as i16).collect();
        let f = TempFile::new(
            "mono.wav",
            &wav_bytes(1, 1, 16_000, 16, &pcm_bytes(&samples)),
        );
        let chunks = collect(&f).await.expect("chunks");
        let lens: Vec<usize> = chunks.iter().map(|c| c.pcm.len()).collect();
        assert_eq!(lens, vec![320, 320, 160]);
        assert!(chunks.iter().all(|c| c.rate == 16_000));
        let joined: Vec<i16> = chunks.into_iter().flat_map(|c| c.pcm).collect();
        assert_eq!(joined, samples);
    }

    #[tokio::test]
    async fn chunk_size_follows_the_rate() {
        let samples = vec![1i16; 1000];
        let f = TempFile::new(
            "r44.wav",
            &wav_bytes(1, 1, 44_100, 16, &pcm_bytes(&samples)),
        );
        let chunks = collect(&f).await.expect("chunks");
        assert_eq!(chunks.first().map(|c| c.pcm.len()), Some(882));
        assert_eq!(chunks.first().map(|c| c.rate), Some(44_100));
    }

    #[tokio::test]
    async fn stereo_is_mixed_down() {
        let frames: [(i16, i16); 3] = [(1000, 3000), (-2000, 2000), (i16::MAX, i16::MAX)];
        let inter: Vec<i16> = frames.iter().flat_map(|&(l, r)| [l, r]).collect();
        let f = TempFile::new(
            "stereo.wav",
            &wav_bytes(1, 2, 8_000, 16, &pcm_bytes(&inter)),
        );
        let chunks = collect(&f).await.expect("chunks");
        let joined: Vec<i16> = chunks.into_iter().flat_map(|c| c.pcm).collect();
        assert_eq!(joined, vec![2000, 0, i16::MAX]);
    }

    #[tokio::test]
    async fn empty_data_is_an_empty_stream() {
        let f = TempFile::new("empty.wav", &wav_bytes(1, 1, 16_000, 16, &[]));
        assert!(collect(&f).await.expect("ok").is_empty());
    }

    #[test]
    fn rejects_non_pcm16() {
        for (name, tag, bits) in [
            ("f32.wav", 3u16, 32u16),
            ("u8.wav", 1, 8),
            ("i24.wav", 1, 24),
        ] {
            let f = TempFile::new(name, &wav_bytes(tag, 1, 16_000, bits, &[0; 64]));
            let err = Box::new(WavFileSource::new(&f.0)).start().err();
            let msg = err.map(|e| e.to_string()).unwrap_or_default();
            assert!(msg.contains("only 16-bit PCM"), "{name}: {msg}");
        }
    }

    #[test]
    fn rejects_garbage_missing_and_truncated_files() {
        let f = TempFile::new("garbage.wav", b"hello world, not a wav file");
        let msg = Box::new(WavFileSource::new(&f.0))
            .start()
            .err()
            .map(|e| e.to_string());
        assert!(msg.is_some_and(|m| m.contains("not a WAV")));

        let missing = Box::new(WavFileSource::new("/definitely/not/here.wav"))
            .start()
            .err();
        assert!(matches!(missing, Some(AudioError::Failed(m)) if m.contains("cannot read")));

        let mut bytes = wav_bytes(1, 1, 16_000, 16, &pcm_bytes(&[5; 100]));
        bytes.truncate(bytes.len() - 50);
        let f = TempFile::new("trunc.wav", &bytes);
        let msg = Box::new(WavFileSource::new(&f.0))
            .start()
            .err()
            .map(|e| e.to_string());
        assert!(msg.is_some_and(|m| m.contains("truncated")));
    }

    #[test]
    fn skips_unknown_chunks_and_handles_odd_padding() {
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend(0u32.to_le_bytes());
        b.extend(b"WAVE");
        b.extend(b"LIST");
        b.extend(3u32.to_le_bytes());
        b.extend([1, 2, 3, 0]); // 3 bytes plus a pad byte
        b.extend(b"fmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(16_000u32.to_le_bytes());
        b.extend(32_000u32.to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(4u32.to_le_bytes());
        b.extend(pcm_bytes(&[7, -7]));
        let (pcm, rate) = decode_wav(&b).expect("decode");
        assert_eq!((pcm, rate), (vec![7, -7], 16_000));
    }

    #[test]
    fn unknown_data_length_takes_the_rest() {
        let mut b = wav_bytes(1, 1, 16_000, 16, &pcm_bytes(&[1, 2, 3]));
        // Overwrite the data chunk length (bytes 40..44) with the "unknown" marker.
        b[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        let (pcm, _) = decode_wav(&b).expect("decode");
        assert_eq!(pcm, vec![1, 2, 3]);
    }

    #[test]
    fn name_mentions_the_file() {
        assert_eq!(WavFileSource::new("/a/b/hello.wav").name(), "wav:hello.wav");
    }
}
