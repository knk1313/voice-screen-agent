//! 入力モード。
//!
//! モードは、エージェントがコンピュータを*どう*操作するかを決める。実際に
//! OS に届くかどうかは、モードの隣で持ち回す別の `live` スイッチが決める
//! （brain の設定、executor、gate の `can_ask`）。live でない実行は、
//! 同じモードで live にしたときの動作を、そのままプレビューする。

use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Mode {
    /// 実際のマウスとキーボード。既定のモード。
    #[default]
    Drive,
    /// アクセシビリティを使って 1 つの対象アプリの中で操作する。使えなければ、
    /// そのプロセスだけにイベントを送る。実際のポインタは動かない。
    Background,
    /// 説明し、指し示し、描く。live かどうかにかかわらず、操作はしない。
    Guide,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Drive => "drive",
            Self::Background => "background",
            Self::Guide => "guide",
        }
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "drive" => Ok(Self::Drive),
            "background" => Ok(Self::Background),
            "guide" => Ok(Self::Guide),
            other => Err(format!(
                "unknown mode {other:?}: use drive, background or guide"
            )),
        }
    }
}

/// live の実行が始まったあと、エージェントがどこまで自分で決めるか。
///
/// `Auto`（製品の既定）: 確認のプロンプトも、コマンドごとのリスク判定もない。
/// コマンドと OS の間にあるのは、強制的に拒否するルール（危険なシェルの
/// テキスト、エージェントを動かすアプリやターミナルへの入力、不明な
/// 受信先）と kill switch だけ。`Ask`: gate の安全検査をすべて行い、
/// リスクのあるコマンドにはプロンプトを出す。ライブラリ側の設定
/// （`BrainConfig`、`GateConfig`）の既定は `Ask`。フロントエンドが選ぶ。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Autonomy {
    #[default]
    Auto,
    Ask,
}

impl Autonomy {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ask => "ask",
        }
    }
}

impl fmt::Display for Autonomy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Autonomy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "ask" => Ok(Self::Ask),
            other => Err(format!("unknown autonomy {other:?}: use auto or ask")),
        }
    }
}

/// 実行中のタスクを、キーボードから止める方法（入力のタップ）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StopKey {
    /// Escape を 1 回押す（key-down）と止まる（メニューバーアプリ）。
    Esc,
    /// 1 秒以内に Escape を 2 回押すと止まる（CLI の既定）。
    #[default]
    EscTwice,
}

impl StopKey {
    pub fn name(self) -> &'static str {
        match self {
            Self::Esc => "esc",
            Self::EscTwice => "esc-twice",
        }
    }
}

impl fmt::Display for StopKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for StopKey {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "esc" | "escape" => Ok(Self::Esc),
            "esc-twice" | "escape-twice" => Ok(Self::EscTwice),
            other => Err(format!("unknown stop key {other:?}: use esc or esc-twice")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_and_drive_is_the_default() {
        assert_eq!(Mode::default(), Mode::Drive);
        for m in [Mode::Drive, Mode::Background, Mode::Guide] {
            assert_eq!(m.name().parse::<Mode>(), Ok(m));
        }
        assert_eq!(" Guide ".parse::<Mode>(), Ok(Mode::Guide));
        assert!("dry-run".parse::<Mode>().is_err());
    }

    #[test]
    fn autonomy_and_stop_key_names_round_trip() {
        assert_eq!(Autonomy::default(), Autonomy::Auto);
        for a in [Autonomy::Auto, Autonomy::Ask] {
            assert_eq!(a.to_string().parse::<Autonomy>(), Ok(a));
        }
        assert_eq!(" ASK ".parse::<Autonomy>(), Ok(Autonomy::Ask));
        assert!("yolo".parse::<Autonomy>().is_err());
        assert_eq!(StopKey::default(), StopKey::EscTwice);
        for k in [StopKey::Esc, StopKey::EscTwice] {
            assert_eq!(k.to_string().parse::<StopKey>(), Ok(k));
        }
        assert_eq!("esc_twice".parse::<StopKey>(), Ok(StopKey::EscTwice));
        assert!("space".parse::<StopKey>().is_err());
    }
}
