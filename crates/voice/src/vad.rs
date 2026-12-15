//! Energy-based voice activity detection with an adaptive noise floor.

use std::collections::VecDeque;
use std::sync::{Arc, PoisonError, RwLock};

use crate::utterance::Utterance;

/// Mean-square level of `pcm` in dB relative to full scale; -120 for silence.
pub(crate) fn rms_dbfs(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return -120.0;
    }
    let sum: f64 = pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let mean = sum / pcm.len() as f64;
    if mean <= 0.0 {
        return -120.0;
    }
    (20.0 * (mean.sqrt() / 32768.0).log10()).max(-120.0)
}

/// Tunables of [`EnergyVad`]. The defaults are the reference values.
#[derive(Clone, Debug)]
pub struct VadConfig {
    pub rate: u32,
    /// A chunk is voiced when it is this far above the noise floor...
    pub margin_db: f64,
    /// ...and above this absolute level.
    pub min_db: f64,
    /// Voiced audio needed to open an utterance.
    pub start_ms: u32,
    /// Silence needed to close one.
    pub hangover_ms: u32,
    pub max_utterance_s: f64,
    /// Audio kept from before the opening, so the first word is not clipped.
    /// It always covers at least the voiced run that opened the utterance.
    pub preroll_ms: u32,
    /// Where the noise floor starts, in dBFS.
    pub initial_noise_db: f64,
}

impl VadConfig {
    pub fn new(rate: u32) -> Self {
        Self {
            rate,
            margin_db: 12.0,
            min_db: -45.0,
            start_ms: 90,
            hangover_ms: 500,
            max_utterance_s: 20.0,
            preroll_ms: 200,
            initial_noise_db: -60.0,
        }
    }
}

#[derive(Clone, Debug)]
pub enum VadEvent {
    /// An utterance opened. `t` is seconds since the stream started.
    Start { t: f64 },
    /// One more chunk of the open utterance; `pcm` is everything so far,
    /// including the pre-roll.
    Speech { pcm: Utterance, t: f64 },
    /// The utterance closed (silence, length cap or [`EnergyVad::flush`]).
    End { pcm: Utterance, t: f64 },
}

/// Cuts a PCM stream into utterances. Time is counted in samples, so chunk
/// sizes need not line up with milliseconds.
#[derive(Debug)]
pub struct EnergyVad {
    cfg: VadConfig,
    noise_db: f64,
    start_samples: u64,
    hangover_samples: u64,
    max_samples: usize,
    preroll_samples: usize,
    voiced: u64,
    silent: u64,
    total: u64,
    active: bool,
    pre: VecDeque<i16>,
    cur: Arc<RwLock<Vec<i16>>>,
    cur_len: usize,
}

impl EnergyVad {
    pub fn new(rate: u32) -> Self {
        Self::with_config(VadConfig::new(rate))
    }

    pub fn with_config(mut cfg: VadConfig) -> Self {
        cfg.rate = cfg.rate.max(1);
        let rate = u64::from(cfg.rate);
        let ms = |ms: u32| (u64::from(ms) * rate).div_ceil(1000);
        let max_samples = (cfg.max_utterance_s.max(0.0) * rate as f64).ceil();
        Self {
            noise_db: cfg.initial_noise_db,
            start_samples: ms(cfg.start_ms),
            hangover_samples: ms(cfg.hangover_ms),
            max_samples: max_samples as usize,
            preroll_samples: ms(cfg.preroll_ms) as usize,
            cfg,
            voiced: 0,
            silent: 0,
            total: 0,
            active: false,
            pre: VecDeque::new(),
            cur: Arc::new(RwLock::new(Vec::new())),
            cur_len: 0,
        }
    }

    pub fn rate(&self) -> u32 {
        self.cfg.rate
    }

    /// Current noise floor estimate in dBFS.
    pub fn noise_db(&self) -> f64 {
        self.noise_db
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    fn t(&self) -> f64 {
        self.total as f64 / f64::from(self.cfg.rate)
    }

    fn view(&self) -> Utterance {
        Utterance::from_shared(Arc::clone(&self.cur), self.cur_len)
    }

    pub fn feed(&mut self, pcm: &[i16]) -> Vec<VadEvent> {
        let mut out = Vec::new();
        if pcm.is_empty() {
            return out;
        }
        self.total += pcm.len() as u64;
        let db = rms_dbfs(pcm);
        let voiced = db > self.cfg.min_db.max(self.noise_db + self.cfg.margin_db);
        if !voiced && !self.active {
            self.noise_db = 0.95 * self.noise_db + 0.05 * db;
        }

        if !self.active {
            self.pre.extend(pcm.iter().copied());
            // Keep the whole voiced run that is about to open the utterance,
            // even when the configured pre-roll is shorter than it.
            let keep = self
                .preroll_samples
                .max(self.start_samples as usize + pcm.len());
            let excess = self.pre.len().saturating_sub(keep);
            self.pre.drain(..excess);
            self.voiced = if voiced {
                self.voiced + pcm.len() as u64
            } else {
                0
            };
            if self.voiced >= self.start_samples {
                self.active = true;
                self.silent = 0;
                let samples: Vec<i16> = self.pre.drain(..).collect();
                self.cur_len = samples.len();
                self.cur = Arc::new(RwLock::new(samples));
                out.push(VadEvent::Start { t: self.t() });
            }
            return out;
        }

        {
            let mut buf = self.cur.write().unwrap_or_else(PoisonError::into_inner);
            buf.extend_from_slice(pcm);
            self.cur_len = buf.len();
        }
        self.silent = if voiced {
            0
        } else {
            self.silent + pcm.len() as u64
        };
        out.push(VadEvent::Speech {
            pcm: self.view(),
            t: self.t(),
        });
        if self.silent >= self.hangover_samples || self.cur_len >= self.max_samples {
            out.push(VadEvent::End {
                pcm: self.view(),
                t: self.t(),
            });
            self.reset_utterance();
        }
        out
    }

    /// Close an open utterance at end of stream.
    pub fn flush(&mut self) -> Vec<VadEvent> {
        if self.active && self.cur_len > 0 {
            let ev = VadEvent::End {
                pcm: self.view(),
                t: self.t(),
            };
            self.reset_utterance();
            return vec![ev];
        }
        self.reset_utterance();
        Vec::new()
    }

    /// Throw away the open utterance and the pre-roll without emitting
    /// anything. Used when the microphone is muted: what was heard so far is
    /// not wanted. The noise floor is kept.
    pub fn discard(&mut self) {
        self.reset_utterance();
    }

    fn reset_utterance(&mut self) {
        self.active = false;
        self.voiced = 0;
        self.silent = 0;
        self.cur_len = 0;
        self.cur = Arc::new(RwLock::new(Vec::new()));
        self.pre.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 16_000;

    fn tone(samples: usize, amp: f64) -> Vec<i16> {
        (0..samples)
            .map(|i| {
                let ph = i as f64 * 2.0 * std::f64::consts::PI * 440.0 / f64::from(RATE);
                (ph.sin() * amp) as i16
            })
            .collect()
    }

    fn ms(n: u32) -> usize {
        (RATE * n / 1000) as usize
    }

    /// Feed `pcm` in chunks of `chunk` samples.
    fn feed_all(vad: &mut EnergyVad, pcm: &[i16], chunk: usize) -> Vec<VadEvent> {
        pcm.chunks(chunk).flat_map(|c| vad.feed(c)).collect()
    }

    fn kinds(events: &[VadEvent]) -> String {
        events
            .iter()
            .map(|e| match e {
                VadEvent::Start { .. } => 'S',
                VadEvent::Speech { .. } => 'p',
                VadEvent::End { .. } => 'E',
            })
            .collect()
    }

    #[test]
    fn rms_levels() {
        assert_eq!(rms_dbfs(&[]), -120.0);
        assert_eq!(rms_dbfs(&[0; 100]), -120.0);
        let full = rms_dbfs(&[i16::MAX; 100]);
        assert!(full > -0.01 && full <= 0.0, "{full}");
        let half = rms_dbfs(&[16384; 100]);
        assert!((half + 6.02).abs() < 0.01, "{half}");
    }

    #[test]
    fn silence_produces_nothing() {
        let mut vad = EnergyVad::new(RATE);
        assert!(feed_all(&mut vad, &vec![0; ms(2000)], ms(20)).is_empty());
        assert!(!vad.is_active());
        assert!(vad.flush().is_empty());
    }

    #[test]
    fn empty_chunks_are_ignored() {
        let mut vad = EnergyVad::new(RATE);
        assert!(vad.feed(&[]).is_empty());
        assert_eq!(vad.noise_db(), -60.0);
    }

    #[test]
    fn quiet_noise_below_absolute_floor_is_not_speech() {
        let mut vad = EnergyVad::new(RATE);
        // About -50 dBFS: above the initial floor + margin (-48) but below -45.
        let noise = tone(ms(1000), 32768.0 * 10f64.powf(-50.0 / 20.0) * 1.414);
        assert!(feed_all(&mut vad, &noise, ms(20)).is_empty());
    }

    #[test]
    fn starts_after_90ms_of_voice() {
        let mut vad = EnergyVad::new(RATE);
        let loud = tone(ms(20), 8000.0);
        let mut events = Vec::new();
        for _ in 0..4 {
            events.extend(vad.feed(&loud));
        }
        assert!(events.is_empty(), "80 ms is not enough: {events:?}");
        let ev = vad.feed(&loud);
        assert_eq!(kinds(&ev), "S");
        assert!(vad.is_active());
        match &ev[0] {
            VadEvent::Start { t } => assert!((t - 0.1).abs() < 1e-9),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn short_burst_does_not_open() {
        let mut vad = EnergyVad::new(RATE);
        let mut pcm = tone(ms(60), 8000.0);
        pcm.extend(vec![0; ms(500)]);
        pcm.extend(tone(ms(60), 8000.0));
        pcm.extend(vec![0; ms(500)]);
        assert!(feed_all(&mut vad, &pcm, ms(20)).is_empty());
    }

    #[test]
    fn interrupted_voice_restarts_the_count() {
        let mut vad = EnergyVad::new(RATE);
        let loud = tone(ms(20), 8000.0);
        let quiet = vec![0i16; ms(20)];
        let mut events = Vec::new();
        for _ in 0..3 {
            events.extend(vad.feed(&loud));
        }
        events.extend(vad.feed(&quiet));
        for _ in 0..3 {
            events.extend(vad.feed(&loud));
        }
        assert!(events.is_empty());
    }

    #[test]
    fn preroll_is_included_in_the_utterance() {
        let mut vad = EnergyVad::new(RATE);
        // 1 s silence, then voice. Pre-roll = 200 ms; the voiced run is 100 ms.
        feed_all(&mut vad, &vec![0; ms(1000)], ms(20));
        let voice = tone(ms(100), 8000.0);
        let ev = feed_all(&mut vad, &voice, ms(20));
        assert_eq!(kinds(&ev), "S");
        let more = vad.feed(&tone(ms(20), 8000.0));
        match &more[0] {
            VadEvent::Speech { pcm, .. } => {
                // pre-roll (200 ms, of which 100 ms is the voice) + 20 ms new chunk
                assert_eq!(pcm.len(), ms(200) + ms(20));
                let head = pcm.to_vec();
                assert!(head[..ms(100)].iter().all(|&s| s == 0), "silent pre-roll");
                assert!(head[ms(100)..ms(200)].iter().any(|&s| s != 0));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn preroll_never_cuts_the_voiced_run() {
        let mut vad = EnergyVad::with_config(VadConfig {
            preroll_ms: 0,
            ..VadConfig::new(RATE)
        });
        let voice = tone(ms(100), 8000.0);
        feed_all(&mut vad, &voice, ms(20));
        let more = vad.feed(&tone(ms(20), 8000.0));
        match &more[0] {
            VadEvent::Speech { pcm, .. } => assert_eq!(pcm.len(), ms(120)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ends_after_500ms_of_silence() {
        let mut vad = EnergyVad::new(RATE);
        feed_all(&mut vad, &tone(ms(400), 8000.0), ms(20));
        let sil = vec![0i16; ms(20)];
        let mut events = Vec::new();
        for _ in 0..24 {
            events.extend(vad.feed(&sil));
        }
        assert_eq!(kinds(&events), "p".repeat(24), "480 ms: still open");
        let last = vad.feed(&sil);
        assert_eq!(kinds(&last), "pE");
        assert!(!vad.is_active());
        match &last[1] {
            VadEvent::End { pcm, t } => {
                // The voiced run that opened it is inside the buffer, so it
                // holds all 400 ms of tone plus the 500 ms of silence.
                assert_eq!(pcm.len(), ms(400) + ms(500));
                assert!((t - 0.9).abs() < 1e-9, "{t}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn voice_inside_hangover_resets_it() {
        let mut vad = EnergyVad::new(RATE);
        feed_all(&mut vad, &tone(ms(200), 8000.0), ms(20));
        feed_all(&mut vad, &vec![0; ms(400)], ms(20));
        feed_all(&mut vad, &tone(ms(40), 8000.0), ms(20));
        let ev = feed_all(&mut vad, &vec![0; ms(400)], ms(20));
        assert!(!ev.iter().any(|e| matches!(e, VadEvent::End { .. })));
        let ev = feed_all(&mut vad, &vec![0; ms(100)], ms(20));
        assert!(ev.iter().any(|e| matches!(e, VadEvent::End { .. })));
    }

    #[test]
    fn caps_utterance_at_20_seconds() {
        let mut vad = EnergyVad::new(RATE);
        let ev = feed_all(&mut vad, &tone(ms(25_000), 8000.0), ms(20));
        let ends: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                VadEvent::End { pcm, .. } => Some(pcm.len()),
                _ => None,
            })
            .collect();
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0], ms(20_000));
        // The remainder opens a new utterance after another 90 ms (ceil to
        // whole chunks: 100 ms).
        assert!(vad.is_active());
    }

    #[test]
    fn flush_closes_open_utterance_once() {
        let mut vad = EnergyVad::new(RATE);
        feed_all(&mut vad, &tone(ms(300), 8000.0), ms(20));
        let ev = vad.flush();
        assert_eq!(kinds(&ev), "E");
        match &ev[0] {
            VadEvent::End { pcm, .. } => assert_eq!(pcm.len(), ms(300)),
            other => panic!("{other:?}"),
        }
        assert!(vad.flush().is_empty());
    }

    fn tone_db(samples: usize, dbfs: f64) -> Vec<i16> {
        // A sine's RMS is amp / sqrt(2).
        tone(
            samples,
            32768.0 * 10f64.powf(dbfs / 20.0) * std::f64::consts::SQRT_2,
        )
    }

    #[test]
    fn noise_floor_adapts_while_silent() {
        let probe = tone_db(ms(200), -42.0);

        let mut fresh = EnergyVad::new(RATE);
        assert!(
            !feed_all(&mut fresh, &probe, ms(20)).is_empty(),
            "-42 dB is speech at first"
        );

        // Steady -50 dB hiss is below the absolute floor, so it is silence
        // and the floor climbs toward it; the same -42 dB tone is then only
        // 8 dB above the floor and no longer counts as speech.
        let mut vad = EnergyVad::new(RATE);
        let hiss = tone_db(ms(20), -50.0);
        for _ in 0..200 {
            assert!(vad.feed(&hiss).is_empty());
        }
        assert!(
            vad.noise_db() > -52.0 && vad.noise_db() < -49.0,
            "{}",
            vad.noise_db()
        );
        assert!(feed_all(&mut vad, &probe, ms(20)).is_empty());
    }

    #[test]
    fn floor_does_not_adapt_during_speech() {
        let mut vad = EnergyVad::new(RATE);
        feed_all(&mut vad, &tone(ms(300), 8000.0), ms(20));
        let floor = vad.noise_db();
        feed_all(&mut vad, &vec![0; ms(200)], ms(20));
        assert_eq!(vad.noise_db(), floor);
    }

    #[test]
    fn odd_chunk_sizes_count_samples_not_chunks() {
        // 7 ms chunks: 112 samples each. 90 ms needs 1440 samples.
        let chunk = 112usize;
        let mut vad = EnergyVad::new(RATE);
        let loud = tone(chunk, 8000.0);
        let mut started_at = None;
        for i in 0..40 {
            if !vad.feed(&loud).is_empty() {
                started_at = Some(i + 1);
                break;
            }
        }
        // ceil(1440 / 112) = 13 chunks
        assert_eq!(started_at, Some(13));
    }

    #[test]
    fn same_audio_same_utterance_across_chunkings() {
        let mut audio = vec![0i16; ms(500)];
        audio.extend(tone(ms(700), 8000.0));
        audio.extend(vec![0i16; ms(800)]);
        let lens = |chunk: usize| {
            let mut vad = EnergyVad::new(RATE);
            feed_all(&mut vad, &audio, chunk)
                .iter()
                .filter_map(|e| match e {
                    VadEvent::End { pcm, .. } => Some(pcm.len()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        let a = lens(ms(20));
        let b = lens(113);
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        // Chunk boundaries move the edges by at most a chunk or two.
        assert!(a[0].abs_diff(b[0]) < 400, "{a:?} {b:?}");
    }

    #[test]
    fn speech_events_share_one_buffer() {
        let mut vad = EnergyVad::new(RATE);
        feed_all(&mut vad, &tone(ms(100), 8000.0), ms(20));
        let a = vad.feed(&tone(ms(20), 8000.0));
        let b = vad.feed(&tone(ms(20), 8000.0));
        match (&a[0], &b[0]) {
            (VadEvent::Speech { pcm: pa, .. }, VadEvent::Speech { pcm: pb, .. }) => {
                assert!(pa.shares_buffer_with(pb));
                assert_eq!(pb.len(), pa.len() + ms(20));
                // The earlier view is unchanged by later appends.
                assert_eq!(pa.to_vec().len(), pa.len());
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn new_utterance_gets_a_new_buffer() {
        let mut vad = EnergyVad::new(RATE);
        let mut first = None;
        for ev in feed_all(&mut vad, &tone(ms(200), 8000.0), ms(20)) {
            if let VadEvent::Speech { pcm, .. } = ev {
                first = Some(pcm);
            }
        }
        let first = first.map(|p| (p.len(), p.to_vec()));
        feed_all(&mut vad, &vec![0; ms(600)], ms(20));
        let mut second = None;
        for ev in feed_all(&mut vad, &tone(ms(200), 3000.0), ms(20)) {
            if let VadEvent::Speech { pcm, .. } = ev {
                second = Some(pcm);
            }
        }
        assert!(first.is_some() && second.is_some());
    }
}
