//! マイク向けの純粋な音声ヘルパー。モノラルへのミックスダウン、float から PCM16 への
//! 変換、ストリーミングの線形リサンプラー(音声には十分な品質)。

/// プレーナーのチャンネル(チャンネルごとに1つの slice)を平均してモノラルにする。
/// 長さの違うチャンネルは、最も短いものに合わせて切る。
pub fn mix_planar(channels: &[&[f32]]) -> Vec<f32> {
    let Some(n) = channels.iter().map(|c| c.len()).min() else {
        return Vec::new();
    };
    if channels.len() == 1 {
        return channels.first().map(|c| c.to_vec()).unwrap_or_default();
    }
    let k = channels.len() as f32;
    (0..n)
        .map(|i| channels.iter().filter_map(|c| c.get(i)).sum::<f32>() / k)
        .collect()
}

/// インターリーブされたフレーム(1フレームあたり `channels` 個のサンプル)を平均して
/// モノラルにする。末尾の不完全なフレームは捨てる。
pub fn mix_interleaved(data: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return data.to_vec();
    }
    let k = channels as f32;
    data.chunks_exact(channels)
        .map(|f| f.iter().sum::<f32>() / k)
        .collect()
}

/// float のサンプル1つ(-1..1、範囲外は丸める)から PCM16 へ。
pub fn f32_to_i16(x: f32) -> i16 {
    if x.is_nan() {
        return 0;
    }
    (x.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// 呼び出しをまたいで位相を保つ線形リサンプラー。チャンク境界でクリックノイズや
/// ずれが出ない。
#[derive(Clone, Debug)]
pub struct Resampler {
    from: u32,
    to: u32,
    /// 次の出力位置。次のブロックの最初のサンプルを基準にした、入力サンプル単位。
    /// `[-1, 0)` の範囲では `prev` から補間する。
    pos: f64,
    prev: Option<f32>,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Self {
            from: from.max(1),
            to: to.max(1),
            pos: 0.0,
            prev: None,
        }
    }

    pub fn output_rate(&self) -> u32 {
        self.to
    }

    /// モノラルの float サンプル1ブロックを、PCM16 にリサンプルする。
    pub fn process(&mut self, input: &[f32]) -> Vec<i16> {
        if self.from == self.to {
            return input.iter().copied().map(f32_to_i16).collect();
        }
        let Some(&first) = input.first() else {
            return Vec::new();
        };
        let n = input.len();
        let step = f64::from(self.from) / f64::from(self.to);
        let prev = self.prev.unwrap_or(first);
        let at = |i: i64| -> f32 {
            if i < 0 {
                prev
            } else {
                usize::try_from(i)
                    .ok()
                    .and_then(|i| input.get(i))
                    .copied()
                    .unwrap_or(prev)
            }
        };
        let last = (n - 1) as f64;
        let mut out = Vec::with_capacity((n as f64 / step) as usize + 2);
        while self.pos <= last {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let i = i as i64;
            let a = at(i);
            let b = if (i + 1) as f64 <= last { at(i + 1) } else { a };
            out.push(f32_to_i16(a + (b - a) * frac));
            self.pos += step;
        }
        self.pos -= n as f64;
        self.prev = input.last().copied();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_and_clips() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), 32767);
        assert_eq!(f32_to_i16(-1.0), -32767);
        assert_eq!(f32_to_i16(3.0), 32767);
        assert_eq!(f32_to_i16(-3.0), -32767);
        assert_eq!(f32_to_i16(f32::NAN), 0);
        assert_eq!(f32_to_i16(0.5), 16384);
    }

    #[test]
    fn mixes_channels() {
        assert_eq!(mix_planar(&[&[1.0, 0.0], &[0.0, 0.0]]), vec![0.5, 0.0]);
        assert_eq!(mix_planar(&[&[0.25, 0.5, 0.75]]), vec![0.25, 0.5, 0.75]);
        assert_eq!(mix_planar(&[&[1.0, 1.0, 1.0], &[1.0]]), vec![1.0]);
        assert!(mix_planar(&[]).is_empty());
        assert_eq!(
            mix_interleaved(&[1.0, 0.0, 0.5, 0.5, 9.0], 2),
            vec![0.5, 0.5]
        );
        assert_eq!(mix_interleaved(&[0.1, 0.2], 1), vec![0.1, 0.2]);
    }

    #[test]
    fn same_rate_is_passthrough() {
        let mut r = Resampler::new(16_000, 16_000);
        assert_eq!(r.process(&[0.0, 0.5, -0.5]), vec![0, 16384, -16384]);
    }

    #[test]
    fn downsamples_48k_to_16k_without_drift() {
        let mut r = Resampler::new(48_000, 16_000);
        let mut total = 0;
        // 1秒分の音声を、中途半端なサイズのブロックに分けて渡す。
        let mut fed = 0;
        for size in [1000usize, 333, 4096, 1, 7].iter().cycle() {
            if fed >= 48_000 {
                break;
            }
            let size = (*size).min(48_000 - fed);
            total += r.process(&vec![0.25; size]).len();
            fed += size;
        }
        assert!((15_999..=16_001).contains(&total), "got {total}");
    }

    #[test]
    fn upsampling_interpolates_across_blocks() {
        let mut r = Resampler::new(8_000, 16_000);
        let a = r.process(&[0.0, 0.5]);
        let b = r.process(&[1.0]);
        // 0.0, 0.25, 0.5 | 0.75, 1.0
        let expect: Vec<i16> = [0.0, 0.25, 0.5, 0.75, 1.0].map(f32_to_i16).to_vec();
        assert_eq!([a, b].concat(), expect);
    }

    #[test]
    fn empty_block_is_empty() {
        let mut r = Resampler::new(44_100, 16_000);
        assert!(r.process(&[]).is_empty());
        assert_eq!(r.output_rate(), 16_000);
    }
}
