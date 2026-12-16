//! アクティブなキーボードレイアウトの、文字からキー入力へのテーブルと、入力した
//! テキストの前後での入力ソースの切り替え。
//!
//! Text Input Sources API(TIS)は、最近の macOS ではメインスレッドで実行されることを
//! assert するが、入力は worker スレッドから post される。そのためテーブルはメイン
//! スレッドで(すでにメインスレッドなら直接、そうでなければメインの dispatch queue を
//! 通して)作ってキャッシュし、worker はキャッシュを読むだけにする。メインスレッドは
//! キューをサービスしなければならない([`super::run_main_queue`] またはオーバーレイの
//! ループ)。そうしないと、テーブルを見つけられない worker は、推測せず、少し待った後に
//! 分かりやすいエラーで失敗する。
//!
//! テーブルは、システムがレイアウトの切り替えを通知したとき
//! (`kTISNotifySelectedKeyboardInputSourceChanged`。メインの run loop 経由で届く)に
//! 作り直す。バックストップとして、[`MAX_AGE`] より古くなったときにも作り直す。

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchTime};
use objc2_core_foundation::{
    CFBoolean, CFData, CFDictionary, CFNotificationCenter, CFNotificationName,
    CFNotificationSuspensionBehavior, CFRetained, CFString, CFType,
};

use crate::ime::{SourceInfo, SwitchSlot, needs_ascii_switch};
use crate::keycodes::{Stroke, build_layout_table, unless_dead_key};

/// 作ったテーブルを信頼する時間。レイアウト切り替えの通知を取りこぼした場合に備え、
/// これを過ぎたら作り直す。
const MAX_AGE: Duration = Duration::from_secs(2);
/// worker が、メインスレッドが最初のテーブルを作るのを待つ時間。
const FIRST_WAIT: Duration = Duration::from_millis(250);
/// worker が、古くなったテーブルの作り直しを要求してから待つ時間。これを過ぎたら、
/// 古いテーブルで答える。
const STALE_WAIT: Duration = Duration::from_millis(100);
/// worker が、メインスレッドによる入力ソースの切り替えを待つ時間。
const SWITCH_WAIT: Duration = Duration::from_millis(500);

const NO_MAIN_LOOP: &str = "the keyboard layout is not available: the main thread is not \
     servicing its queue (run vsa_macos::run_main_queue or the overlay on the main thread)";

#[derive(Default)]
struct Cache {
    table: Option<HashMap<char, Stroke>>,
    built: Option<Instant>,
    /// 作り直しがメインスレッドにキューされていて、まだ実行されていない。
    pending: bool,
}

struct Shared {
    cache: Mutex<Cache>,
    ready: Condvar,
}

fn shared() -> &'static Shared {
    static S: OnceLock<Shared> = OnceLock::new();
    S.get_or_init(|| Shared {
        cache: Mutex::new(Cache::default()),
        ready: Condvar::new(),
    })
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn TISCopyCurrentKeyboardInputSource() -> *mut c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardInputSource() -> *mut c_void;
    fn TISCopyCurrentASCIICapableKeyboardLayoutInputSource() -> *mut c_void;
    fn TISGetInputSourceProperty(source: *mut c_void, key: *const c_void) -> *mut c_void;
    fn TISSelectInputSource(source: *mut c_void) -> i32;
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISPropertyInputSourceType: *const c_void;
    static kTISPropertyInputSourceIsASCIICapable: *const c_void;
    static kTISNotifySelectedKeyboardInputSourceChanged: *const c_void;
    fn LMGetKbdType() -> u8;
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn UCKeyTranslate(
        key_layout_ptr: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
}

const K_UC_KEY_ACTION_DOWN: u16 = 0;
const K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK: u32 = 1;

/// TIS の "Copy" 関数が返す +1 の CF オブジェクトの所有権を取る。
fn owned(ptr: *mut c_void) -> Option<CFRetained<CFType>> {
    let nn = NonNull::new(ptr.cast::<CFType>())?;
    // SAFETY: TIS の Copy 関数は +1 の参照(または null で、上で処理済み)を返すので、
    // 余分な retain なしでラップすると、参照カウントが釣り合う。
    Some(unsafe { CFRetained::from_raw(nn) })
}

fn as_source(source: &CFType) -> *mut c_void {
    (source as *const CFType).cast_mut().cast()
}

/// 入力ソースのプロパティ。ソースから借りたもの(Get rule)。
fn property(source: &CFType, key: *const c_void) -> Option<&CFType> {
    // SAFETY: `source` は生きた TISInputSourceRef で、`key` は TIS のプロパティ名の定数の
    // 1つである。結果は retain されておらず、`source` が生きている間は有効で、それは
    // 返す lifetime が保証する。
    let value = unsafe { TISGetInputSourceProperty(as_source(source), key) };
    // SAFETY: null でないプロパティ値は、生きた CF オブジェクトである。
    NonNull::new(value.cast::<CFType>()).map(|p| unsafe { p.as_ref() })
}

/// 入力ソースの `uchr` レイアウトのバイト列(コピーして取り出したもの)。
fn layout_bytes(source: &CFType) -> Option<Vec<u8>> {
    // SAFETY: Carbon がエクスポートする定数の CFString。
    let key = unsafe { kTISPropertyUnicodeKeyLayoutData };
    let data = property(source, key)?.downcast_ref::<CFData>()?;
    let v = data.to_vec();
    (!v.is_empty()).then_some(v)
}

/// `UCKeyTranslate` の1回の呼び出し。入力されるテキストと、その後のデッドキーの状態。
fn uc_translate(
    uchr: &[u32],
    code: u16,
    uc_mod: u32,
    kbd_type: u32,
    options: u32,
) -> (Option<String>, u32) {
    let mut dead: u32 = 0;
    let mut chars = [0u16; 4];
    let mut len: usize = 0;
    // SAFETY: `uchr` は完全な `uchr` リソースを持ち(u32 にアラインされている)、
    // 出力用ポインタは有効で、`chars` は `chars.len()` 個の単位の余裕がある。
    let err = unsafe {
        UCKeyTranslate(
            uchr.as_ptr().cast(),
            code,
            K_UC_KEY_ACTION_DOWN,
            uc_mod,
            kbd_type,
            options,
            &mut dead,
            chars.len(),
            &mut len,
            chars.as_mut_ptr(),
        )
    };
    if err != 0 || len == 0 || len > chars.len() {
        return (None, dead);
    }
    let text = chars.get(..len).and_then(|u| String::from_utf16(u).ok());
    (text, dead)
}

/// `uchr` のレイアウトで、`uc_mod` を付けたときに `code` が入力するもの。デッドキー
/// なら `None`(入力ではなく、アクセントのシーケンスを始めてしまう)。
fn translate(uchr: &[u32], code: u16, uc_mod: u32, kbd_type: u32) -> Option<String> {
    let (text, _) = uc_translate(
        uchr,
        code,
        uc_mod,
        kbd_type,
        K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK,
    );
    text.as_ref()?;
    let (_, dead) = uc_translate(uchr, code, uc_mod, kbd_type, 0);
    unless_dead_key(text, dead)
}

/// バイト列から u32 のワードへ。`uchr` 構造体が適切にアラインされるようにする。
fn aligned(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks(4)
        .map(|c| {
            let mut w = [0u8; 4];
            for (d, s) in w.iter_mut().zip(c) {
                *d = *s;
            }
            u32::from_ne_bytes(w)
        })
        .collect()
}

fn table_for(source: &CFType, kbd_type: u32) -> HashMap<char, Stroke> {
    let Some(bytes) = layout_bytes(source) else {
        return HashMap::new();
    };
    let uchr = aligned(&bytes);
    build_layout_table(|code, m| translate(&uchr, code, m, kbd_type))
}

/// TIS でテーブルを作る。メインスレッドで実行しなければならない。
fn build_with_tis() -> HashMap<char, Stroke> {
    // SAFETY: LMGetKbdType は引数を取らない。
    let kbd_type = u32::from(unsafe { LMGetKbdType() });
    // SAFETY: 単なる Copy 関数。所有権は `owned` が扱う。
    let current = owned(unsafe { TISCopyCurrentKeyboardLayoutInputSource() });
    let mut table = current
        .as_deref()
        .map(|s| table_for(s, kbd_type))
        .unwrap_or_default();
    // ラテン文字でないレイアウト: `cmd+c` が解決できるよう、ASCII 入力可能な
    // レイアウトを統合する。
    // SAFETY: 上と同じ。
    if let Some(ascii) = owned(unsafe { TISCopyCurrentASCIICapableKeyboardLayoutInputSource() }) {
        for (k, v) in table_for(&ascii, kbd_type) {
            table.entry(k).or_insert(v);
        }
    }
    table
}

fn store(table: HashMap<char, Stroke>) {
    let s = shared();
    let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
    c.table = Some(table);
    c.built = Some(Instant::now());
    c.pending = false;
    s.ready.notify_all();
}

/// ユーザーがキーボードレイアウトや入力ソースを切り替えたときに、CoreFoundation が
/// (メインの run loop 経由で)呼ぶ。
unsafe extern "C-unwind" fn layout_changed(
    _center: *mut CFNotificationCenter,
    _observer: *mut c_void,
    _name: *const CFNotificationName,
    _object: *const c_void,
    _info: *const CFDictionary,
) {
    // CoreFoundation の中へ unwind してはならない。
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if super::is_main_thread() {
            store(build_with_tis());
        } else {
            let mut c = shared().cache.lock().unwrap_or_else(|e| e.into_inner());
            c.built = None;
            request_main_rebuild(&mut c);
        }
    }));
}

/// [`layout_changed`] を1回だけ登録する(メインスレッドで行うので、配信は
/// メインの run loop 経由になる)。
fn watch_layout_changes() {
    static WATCHING: AtomicBool = AtomicBool::new(false);
    if WATCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(center) = CFNotificationCenter::distributed_center() else {
        WATCHING.store(false, Ordering::Release);
        return;
    };
    // SAFETY: Carbon がエクスポートする定数の CFString で、プロセスが生きている間
    // 有効である。
    let name = unsafe { kTISNotifySelectedKeyboardInputSourceChanged };
    // SAFETY: 上と同じ。null でない定数は、生きた CFString である。
    let name = NonNull::new(name.cast_mut().cast::<CFString>()).map(|p| unsafe { p.as_ref() });
    if name.is_none() {
        WATCHING.store(false, Ordering::Release);
        return;
    }
    // observer は、外すときのトークンにすぎない(外すことはない。監視はプロセスの間
    // 続く)。static のアドレスは一意で、変わらない。
    let token: *const c_void = (&WATCHING as *const AtomicBool).cast();
    // SAFETY: `layout_changed` は CFNotificationCallback に合い、プロセス全体の状態
    // だけに触れる。名前は有効な CFString で、null のオブジェクトは、どの送信元にも
    // 一致する。
    unsafe {
        center.add_observer(
            token,
            Some(layout_changed),
            name,
            std::ptr::null(),
            CFNotificationSuspensionBehavior::DeliverImmediately,
        );
    }
}

/// メインスレッドなら、今すぐ作り、レイアウトの切り替えを監視する。
/// [`crate::warm_keyboard_layout`] を参照。
pub fn warm_keyboard_layout() {
    if super::is_main_thread() {
        watch_layout_changes();
        store(build_with_tis());
    }
}

/// すでにキューされていなければ、メインスレッドに作り直しをキューする。
fn request_main_rebuild(c: &mut Cache) {
    if c.pending {
        return;
    }
    c.pending = true;
    DispatchQueue::main().exec_async(|| store(build_with_tis()));
}

/// アクティブなレイアウトで `ch`(小文字にしたもの)を入力するキー入力。レイアウトに
/// その文字のキーがなければ `Ok(None)`。テーブルがなく、メインスレッドが
/// [`FIRST_WAIT`] 以内に作らなかった場合は失敗する。
pub fn stroke_for(ch: char) -> Result<Option<Stroke>, String> {
    let ch = ch.to_lowercase().next().unwrap_or(ch);
    let s = shared();
    if super::is_main_thread() {
        let fresh = {
            let c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
            c.built.is_some_and(|t| t.elapsed() < MAX_AGE)
        };
        if !fresh {
            store(build_with_tis());
        }
        let c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
        return Ok(c.table.as_ref().and_then(|t| t.get(&ch)).copied());
    }
    let mut c = s.cache.lock().unwrap_or_else(|e| e.into_inner());
    let stale = c.built.is_none_or(|t| t.elapsed() >= MAX_AGE);
    if stale {
        request_main_rebuild(&mut c);
        let wait = if c.table.is_none() {
            FIRST_WAIT
        } else {
            STALE_WAIT
        };
        let (guard, _) = s
            .ready
            .wait_timeout_while(c, wait, |c| c.pending)
            .unwrap_or_else(|e| e.into_inner());
        c = guard;
    }
    match c.table.as_ref() {
        Some(t) => Ok(t.get(&ch).copied()),
        None => Err(NO_MAIN_LOOP.to_owned()),
    }
}

/// 入力の前に選んでおき、後で選び直す入力ソース。
pub struct SavedSource(CFRetained<CFType>);

// SAFETY: TISInputSourceRef は、参照カウントがスレッドセーフな不変の CF オブジェクトで、
// TIS に渡すのはメインスレッドでだけである。
unsafe impl Send for SavedSource {}

fn source_info(source: &CFType) -> SourceInfo {
    // SAFETY: Carbon がエクスポートする定数の CFString。
    let (k_id, k_type, k_ascii) = unsafe {
        (
            kTISPropertyInputSourceID,
            kTISPropertyInputSourceType,
            kTISPropertyInputSourceIsASCIICapable,
        )
    };
    let text = |key| {
        property(source, key)
            .and_then(|v| v.downcast_ref::<CFString>())
            .map(|s| s.to_string())
            .unwrap_or_default()
    };
    SourceInfo {
        id: text(k_id),
        kind: text(k_type),
        ascii_capable: property(source, k_ascii)
            .and_then(|v| v.downcast_ref::<CFBoolean>())
            .is_some_and(|b| b.as_bool()),
    }
}

/// メインスレッドで: 現在のソースと、ASCII 入力可能なソース。現在のソースが入力した
/// テキストを変換しうる場合に限る。
fn composing_sources() -> Option<(CFRetained<CFType>, CFRetained<CFType>)> {
    // SAFETY: 単なる Copy 関数。所有権は `owned` が扱う。
    let current = owned(unsafe { TISCopyCurrentKeyboardInputSource() })?;
    // SAFETY: 上と同じ。
    let ascii = owned(unsafe { TISCopyCurrentASCIICapableKeyboardInputSource() })?;
    needs_ascii_switch(&source_info(&current), &source_info(&ascii)).then_some((current, ascii))
}

/// メインスレッドで: `source` を選び、そのための文字テーブルをすぐに作り直す
/// (切り替え後の最初のキーが、前のソースのテーブルを使ってはならない)。TIS の
/// ステータスを返す。
fn select_on_main(source: &CFType) -> i32 {
    // SAFETY: `source` は、呼び出しの間、生きた入力ソースである。
    let err = unsafe { TISSelectInputSource(as_source(source)) };
    store(build_with_tis());
    err
}

/// メインスレッドで: 現在のソースが入力したテキストを変換しうるなら、ASCII 入力可能な
/// ソースを選ぶ。復元するソースを返す。
fn select_ascii_on_main() -> Result<Option<SavedSource>, String> {
    let Some((current, ascii)) = composing_sources() else {
        return Ok(None);
    };
    let err = select_on_main(&ascii);
    if err != 0 {
        return Err(format!(
            "cannot switch to an ASCII input source before typing (error {err})"
        ));
    }
    Ok(Some(SavedSource(current)))
}

/// 最後のテキストイベントを post した後も、テキストイベントがアプリに向かっている
/// 間はある。ソースは、この時間が過ぎた後でだけ返す。
const RESTORE_DELAY: Duration = Duration::from_millis(150);
/// 明示的な復元がない場合、最後のテキストイベントからこの時間たつとソースを返す
/// (切り替えがコマンドより長く続かないようにする、バックストップ)。
const IDLE_RESTORE: Duration = Duration::from_millis(400);

const MAIN_BUSY: &str = "cannot check the input method before typing: the main thread is not \
     servicing its queue";

type Slot = Arc<Mutex<SwitchSlot<SavedSource>>>;

fn lock_slot(slot: &Slot) -> MutexGuard<'_, SwitchSlot<SavedSource>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// 1つのバックエンド向けの、入力したテキストの前後での入力ソースの切り替え。
///
/// 変換中の入力メソッド(日本語、中国語、韓国語など)は、post したテキストを仮名に
/// したり、未確定のまま残したりする。そのため、システム全体へのテキストの前に、
/// 現在の ASCII 入力可能なソースを選ぶ。ユーザーのソースは、[`TypingSource::restore`]
/// (次のテキスト以外のイベントの前、コマンドの終わり、drop のとき)で選び直す。
/// それができなければ、最後のテキストイベントの [`IDLE_RESTORE`] 後に自動で選び直す。
/// メインスレッドのジョブが遅れすぎた切り替えは、行われない([`crate::handoff`] を
/// 参照)。
pub struct TypingSource {
    slot: Slot,
}

impl Default for TypingSource {
    fn default() -> Self {
        Self {
            slot: Arc::new(Mutex::new(SwitchSlot::default())),
        }
    }
}

impl TypingSource {
    /// テキストイベントの前。`may_switch == false`(1つのプロセスに post するテキスト、
    /// Background モード)の場合、システム全体のソースは決して変えない。アクティブな
    /// ソースがテキストを変換してしまうなら、代わりに失敗する。
    pub fn before_text(&self, may_switch: bool) -> Result<(), String> {
        {
            let mut slot = lock_slot(&self.slot);
            if slot.is_switched() {
                // 入力は続く。今より前に予約されたアイドル時の復元は、実行してはならない。
                slot.typed();
                return Ok(());
            }
        }
        if !may_switch {
            let composing = super::on_main(SWITCH_WAIT, || composing_sources().is_some())
                .ok_or_else(|| MAIN_BUSY.to_owned())?;
            return if composing {
                Err("the active input method would compose this text".to_owned())
            } else {
                Ok(())
            };
        }
        let saved = super::on_main_unless_late(SWITCH_WAIT, select_ascii_on_main)
            .ok_or_else(|| MAIN_BUSY.to_owned())??;
        if let Some(saved) = saved {
            lock_slot(&self.slot).switched(saved);
            std::thread::sleep(SOURCE_SETTLE);
        }
        Ok(())
    }

    /// テキストイベントの後。アイドル時の復元を予約する。
    pub fn after_text(&self) {
        let generation = {
            let mut slot = lock_slot(&self.slot);
            if !slot.is_switched() {
                return;
            }
            slot.typed()
        };
        let Ok(when) = DispatchTime::try_from(IDLE_RESTORE) else {
            return;
        };
        let slot = Arc::clone(&self.slot);
        // メインスレッドで実行される。中に panic するものはない(dispatch は
        // `extern "C"` の trampoline を通して呼ぶ)。
        let _ = DispatchQueue::main().after(when, move || {
            let saved = lock_slot(&slot).take_if_idle(generation);
            if let Some(saved) = saved
                && select_on_main(&saved.0) != 0
            {
                crate::ime::note_restore_failure();
            }
        });
    }

    /// 切り替えていたなら、ユーザーのソースを今すぐ選び直す。[`RESTORE_DELAY`] 後に、
    /// メインスレッドで行う。メインスレッドが遅れた場合、復元は後でそこで実行される
    /// (そして完了したものとして扱う)。選び直しに失敗したときは TIS のステータスを
    /// 持つ `Err`。失敗は [`crate::take_restore_failure`] 向けにも記録する。
    pub fn restore(&self) -> Result<(), i32> {
        let saved = lock_slot(&self.slot).take();
        let Some(saved) = saved else {
            return Ok(());
        };
        std::thread::sleep(RESTORE_DELAY);
        let status = super::on_main(SWITCH_WAIT, move || {
            // フィールドではなく、`SavedSource` 全体(`Send`)を move する。
            let saved = saved;
            select_on_main(&saved.0)
        });
        match status {
            Some(err) if err != 0 => {
                crate::ime::note_restore_failure();
                Err(err)
            }
            _ => Ok(()),
        }
    }
}

/// ASCII のソースへの切り替えの前後に置く待ち。すでに post したイベントが、post した
/// 時点のソースの下で処理されるようにする。
const SOURCE_SETTLE: Duration = Duration::from_millis(30);
