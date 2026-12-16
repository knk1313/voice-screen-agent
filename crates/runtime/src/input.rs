//! 稼働中の入力バックエンドを指す、プロセス全体のハンドル。実行が固まっているときや
//! プロセスが終了する直前(2回目の Ctrl-C、SIGTERM、SIGHUP、SIGQUIT、Ctrl-Z、panic)
//! でも、kill switch が押さえているキーとボタンを離せるようにする。
//!
//! executor は、[`SharedInput::install`] が返すハンドルを通して送る。送ったイベント
//! ごとに、ターゲット別の押さえている状態を更新する([`HeldState::apply`])。
//! 押さえている状態は専用のロックの下に置く。そのロックは、コピーや更新のときだけ
//! 取り、送信中には決して取らない。そのため、[`SharedInput::release_all`] は常に
//! それを見られる。バックエンドが使用中のとき(送信がメインスレッドを待つことが
//! ある)や、保持していたスレッドが panic したときは、代わりにフォールバック用の
//! ファクトリが作る新しいバックエンドから release を送る。
//!
//! [`SharedInput::shutdown`] はバックエンドも drop する。macOS では、メインスレッドが
//! まだキューを処理している間に drop しなければならない。

use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use vsa_act::release_all_events;
use vsa_types::{HeldState, InputBackend, InputError, OsEvent, PostTarget};

/// インストール済みのバックエンドが使用中のとき、release 用に新しいバックエンドを作る。
pub type FallbackBackend = Arc<dyn Fn() -> Option<Box<dyn InputBackend>> + Send + Sync>;

/// 送ったイベントから分かる、ターゲットごとに押さえているもの。
type Held = Vec<(PostTarget, HeldState)>;

/// 自由に clone してよい。すべての clone が1つのバックエンドを共有する。
#[derive(Clone, Default)]
pub struct SharedInput {
    backend: Arc<Mutex<Option<Box<dyn InputBackend>>>>,
    held: Arc<Mutex<Held>>,
    fallback: Option<FallbackBackend>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// `held` にあるすべてのものの release を、ターゲットごとに返す。
fn releases(held: &Held) -> Vec<(OsEvent, PostTarget)> {
    held.iter()
        .flat_map(|(target, state)| {
            release_all_events(&mut state.clone())
                .into_iter()
                .map(move |e| (e, *target))
        })
        .collect()
}

/// `events` を送り、そのあとバックエンドを落ち着かせる(settle)。送れた数を返す。
fn post_all(backend: &mut dyn InputBackend, events: &[(OsEvent, PostTarget)]) -> usize {
    let posted = events
        .iter()
        .filter(|(e, t)| backend.post(e, *t).is_ok())
        .count();
    backend.settle();
    posted
}

impl SharedInput {
    pub fn new() -> Self {
        Self::default()
    }

    /// インストール済みのバックエンドが使用中のとき、release の送信に `fallback` を使う
    /// (runtime は新しい `CgEventBackend` を渡す)。
    pub fn with_fallback(mut self, fallback: FallbackBackend) -> Self {
        self.fallback = Some(fallback);
        self
    }

    /// `backend` を保持し、executor が送信に使うハンドルを返す。
    pub fn install(&self, backend: Box<dyn InputBackend>) -> Box<dyn InputBackend> {
        let name = backend.name().to_owned();
        *lock(&self.backend) = Some(backend);
        Box::new(Handle {
            backend: Arc::clone(&self.backend),
            held: Arc::clone(&self.held),
            name,
        })
    }

    /// インストール済みのバックエンドへの別のハンドル(新しいタスクの executor 用)。
    /// 何もインストールされていない間、送信は失敗する。
    pub fn handle(&self) -> Box<dyn InputBackend> {
        let name = lock(&self.backend)
            .as_ref()
            .map_or_else(|| "shared".to_owned(), |b| b.name().to_owned());
        Box::new(Handle {
            backend: Arc::clone(&self.backend),
            held: Arc::clone(&self.held),
            name,
        })
    }

    /// バックエンドがインストールされているとき(live のセッション)true。
    pub fn is_installed(&self) -> bool {
        lock(&self.backend).is_some()
    }

    /// 現在押さえているものを、ターゲットごとに返す(コピー)。
    pub fn held(&self) -> Vec<(PostTarget, HeldState)> {
        lock(&self.held).clone()
    }

    /// 押さえているものすべてを、全ターゲットに対して release する。そのあとバック
    /// エンドを settle する。バックエンドを最大 `wait` だけ待ち(送信中のことがある)、
    /// それでも使用中ならフォールバックのバックエンドから送る。これ以上は決して
    /// ブロックしないので、panic フックからでも安全に呼べる。送ったイベントの数を
    /// 返す。何も押さえていなくてもバックエンドは settle する。途中で打ち切られた
    /// `type` はキーを押さえていないが、キーボードの入力ソースを切り替えている
    /// かもしれず、settle がそれを元に戻すためである。
    pub fn release_all(&self, wait: Duration) -> usize {
        let events = releases(&lock(&self.held));
        if events.is_empty() {
            if let Some(mut slot) = try_lock_for(&self.backend, wait)
                && let Some(backend) = slot.as_mut()
            {
                backend.settle();
            }
            return 0;
        }
        let posted = match try_lock_for(&self.backend, wait) {
            Some(mut slot) => match slot.as_mut() {
                Some(backend) => post_all(backend.as_mut(), &events),
                None => 0,
            },
            None => match self.fallback.as_ref().and_then(|make| make()) {
                Some(mut backend) => post_all(backend.as_mut(), &events),
                // 何も送れなかった: 後の再試行のために、記録は残す。
                None => return 0,
            },
        };
        lock(&self.held).clear();
        posted
    }

    /// すべてを release して、バックエンドを drop する。以後の送信は失敗する。
    pub fn shutdown(&self, wait: Duration) {
        self.release_all(wait);
        let backend = try_lock_for(&self.backend, wait).and_then(|mut b| b.take());
        drop(backend);
    }
}

fn try_lock_for<T>(m: &Mutex<T>, wait: Duration) -> Option<MutexGuard<'_, T>> {
    let end = Instant::now() + wait;
    loop {
        match m.try_lock() {
            Ok(g) => return Some(g),
            Err(TryLockError::Poisoned(e)) => return Some(e.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() < end => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(TryLockError::WouldBlock) => return None,
        }
    }
}

/// executor が持つもの: 共有バックエンド経由で送る。
struct Handle {
    backend: Arc<Mutex<Option<Box<dyn InputBackend>>>>,
    held: Arc<Mutex<Held>>,
    name: String,
}

impl InputBackend for Handle {
    fn name(&self) -> &str {
        &self.name
    }

    fn post(&mut self, event: &OsEvent, target: PostTarget) -> Result<(), InputError> {
        let mut slot = lock(&self.backend);
        let backend = slot
            .as_mut()
            .ok_or_else(|| InputError::Failed("input is shut down".to_owned()))?;
        backend.post(event, target)?;
        let mut held = lock(&self.held);
        match held.iter_mut().find(|(t, _)| *t == target) {
            Some((_, state)) => state.apply(event),
            None => {
                let mut state = HeldState::default();
                state.apply(event);
                held.push((target, state));
            }
        }
        Ok(())
    }

    fn settle(&mut self) {
        if let Some(backend) = lock(&self.backend).as_mut() {
            backend.settle();
        }
    }
}

#[cfg(test)]
mod tests {
    use vsa_act::RecordingBackend;
    use vsa_types::{GlobalPoint, Key, Modifiers, MouseButton};

    use super::*;

    fn key(name: &str) -> Key {
        Key::canonical(name).expect("key")
    }

    fn down(k: &str) -> OsEvent {
        OsEvent::KeyDown {
            key: key(k),
            flags: Modifiers::empty(),
        }
    }

    fn mouse_down(button: MouseButton) -> OsEvent {
        OsEvent::MouseDown {
            at: Some(GlobalPoint::new(1.0, 1.0)),
            button,
            click_state: 1,
            flags: Modifiers::empty(),
        }
    }

    #[test]
    fn held_input_follows_posted_events_per_target() {
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle
            .post(&mouse_down(MouseButton::Right), PostTarget::Process(7))
            .expect("post");
        let held = shared.held();
        assert_eq!(held.len(), 2);
        assert_eq!(held[0].1.keys, vec![key("cmd")]);
        assert_eq!(held[1].1.button, Some(MouseButton::Right));
    }

    #[test]
    fn release_all_posts_the_releases_per_target_from_outside_and_settles() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        handle
            .post(&mouse_down(MouseButton::Left), PostTarget::Process(7))
            .expect("post");
        rec.clear();
        let n = shared.clone().release_all(Duration::from_millis(50));
        assert_eq!(n, 2);
        let posted = rec.posted_with_targets();
        assert!(
            posted
                .iter()
                .any(|(e, t)| matches!(e, OsEvent::KeyUp { .. }) && *t == PostTarget::Hid)
        );
        assert!(
            posted
                .iter()
                .any(|(e, t)| matches!(e, OsEvent::MouseUp { .. }) && *t == PostTarget::Process(7))
        );
        assert_eq!(rec.settles(), 1, "the release path settles the backend");
        // もう何も押さえていない。
        assert_eq!(shared.release_all(Duration::ZERO), 0);
    }

    #[test]
    fn release_all_settles_even_when_nothing_is_held() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let _handle = shared.install(Box::new(rec.clone()));
        assert_eq!(shared.release_all(Duration::from_millis(50)), 0);
        assert!(rec.posted().is_empty());
        assert_eq!(rec.settles(), 1, "the input source is given back");
    }

    #[test]
    fn the_handle_passes_settle_on_to_the_backend() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.settle();
        assert_eq!(rec.settles(), 1);
    }

    #[test]
    fn a_second_handle_posts_through_the_same_backend_and_held_state() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut first = shared.install(Box::new(rec.clone()));
        first.post(&down("cmd"), PostTarget::Hid).expect("post");
        drop(first);
        let mut second = shared.handle();
        second.post(&down("shift"), PostTarget::Hid).expect("post");
        assert_eq!(rec.posted().len(), 2);
        assert_eq!(shared.held()[0].1.keys.len(), 2);
        assert!(shared.is_installed());
        assert!(
            SharedInput::new()
                .handle()
                .post(&down("a"), PostTarget::Hid)
                .is_err()
        );
    }

    #[test]
    fn shutdown_drops_the_backend_and_later_posts_fail() {
        let rec = RecordingBackend::new();
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(rec.clone()));
        handle.post(&down("option"), PostTarget::Hid).expect("post");
        shared.shutdown(Duration::from_millis(50));
        assert!(matches!(rec.posted().last(), Some(OsEvent::KeyUp { .. })));
        assert!(handle.post(&down("a"), PostTarget::Hid).is_err());
        assert_eq!(shared.release_all(Duration::ZERO), 0);
    }

    #[test]
    fn a_busy_backend_is_bypassed_through_the_fallback() {
        let fresh = RecordingBackend::new();
        let made = fresh.clone();
        let shared = SharedInput::new().with_fallback(Arc::new(move || {
            Some(Box::new(made.clone()) as Box<dyn InputBackend>)
        }));
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("shift"), PostTarget::Hid).expect("post");
        // executor が送信の途中で固まっている: バックエンドのロックが取られている。
        let busy = lock(&shared.backend);
        let t = Instant::now();
        assert_eq!(shared.release_all(Duration::from_millis(30)), 1);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(busy);
        assert!(matches!(fresh.posted().as_slice(), [OsEvent::KeyUp { .. }]));
        assert_eq!(fresh.settles(), 1);
        assert!(shared.held().is_empty());
    }

    #[test]
    fn without_a_fallback_a_busy_backend_releases_nothing_and_does_not_block() {
        let shared = SharedInput::new();
        let mut handle = shared.install(Box::new(RecordingBackend::new()));
        handle.post(&down("cmd"), PostTarget::Hid).expect("post");
        let busy = lock(&shared.backend);
        let t = Instant::now();
        assert_eq!(shared.release_all(Duration::from_millis(30)), 0);
        assert!(t.elapsed() < Duration::from_secs(1));
        drop(busy);
    }
}
