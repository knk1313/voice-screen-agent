//! 対象アプリ向けの Accessibility(macOS)と、Background モードの executor。
//!
//! - [`AxElementSource`] は1つのアプリの accessibility ツリーを、番号つきの
//!   [`vsa_types::ElementTable`] に読み込む(操作できる role を先に、既定で最大40要素(`VSA_MAX_ELEMENTS`)、
//!   rect はフレームのピクセル単位)。ツリーの走査は属性をまとめて読み(ノードあたり
//!   プロセス間呼び出しは1〜2回)、フォーカス中のウィンドウ、メインウィンドウ、その他の
//!   順にたどり、約1秒たつか、アプリが応答しなくなった時点で止めて、テーブルに
//!   `truncated` の印を付ける。パスワードフィールドは role と subrole だけを読み、その
//!   配下は訪れない。最新のテーブルの生きたハンドルを覚えているので、`press #N` が
//!   それに対して操作できる。`latest()` は accessibility を一切呼ばずにそのテーブルを返す。
//! - [`BackgroundExecutor`] はユーザーの実際のポインタを動かさずにコマンドを実行する。
//!   別の [`vsa_types::CommandSink`] をラップするデコレータで、まず accessibility で
//!   処理し(press、フォーカス、テキスト挿入、確定、キャンセル)、それ以外は変更せずに
//!   `fallback` の sink に渡す。CLI は `PostTarget::Process(pid)` に post する
//!   `vsa-act` のイベント executor を渡すので、イベント post のループと押下中の入力の
//!   追跡は1か所にまとまる。
//! - [`DriveElementSource`] と [`DriveExecutor`](Drive モード)は、最前面にあるアプリ
//!   (エージェントをホストしているアプリは除く)のテーブルを毎ターン読み、`#N` を実際の
//!   ポインタで操作する。何も押下されていない普通のコントロールには `AXPress`、それ以外は
//!   要素の中心をポインタでクリックする。`type #N` はクリックしてから入力する。
//! - [`is_trusted`] は、このプロセスが Accessibility を使えるかを返す。[`focused_app_pid`] は、
//!   キーボードの焦点を持つアプリの pid を返す。
//!
//! 判断はすべてプラットフォーム非依存のモジュールにあり、小さな node trait に対して
//! 書かれ、メモリ上のツリーですべての OS でテストされる。macOS のモジュールは
//! `AXUIElement` をそれに合わせるだけである。それ以外のプラットフォームでは公開型は
//! あるが何もしない。`table_for` は `None` を返し、`execute` は `unsupported` を報告する。

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod drive;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod exec;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod focus;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod node;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod plan;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod table;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod text;

#[cfg(test)]
mod fake;

#[cfg(target_os = "macos")]
mod imp;
#[cfg(not(target_os = "macos"))]
mod stub;

#[cfg(target_os = "macos")]
pub use imp::{
    AxElementSource, BackgroundExecutor, DriveElementSource, DriveExecutor, focused_app_pid,
    is_trusted,
};
#[cfg(not(target_os = "macos"))]
pub use stub::{
    AxElementSource, BackgroundExecutor, DriveElementSource, DriveExecutor, focused_app_pid,
    is_trusted,
};
