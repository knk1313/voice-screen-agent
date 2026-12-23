//! macOS: プラットフォーム非依存の node trait の裏にある、本物の `AXUIElement`。
//!
//! 所有権: 保持する `AXUIElementRef` / `CFTypeRef` はすべて、`core_foundation` の RAII
//! ラッパーの中にある。`...Create...` と `...Copy...` 関数が返す値は +1 で、create rule で
//! ラップする。コンテナの内側から借りた値(配列の要素やフレームワークの定数)は、
//! 保持(retain)する get rule でラップする。どのポインタも、ラップする前に null を
//! 確認する。
//!
//! バッチ読み取り(`AXUIElementCopyMultipleAttributeValues`): 返される CFArray は +1 で、
//! create rule でラップする。その要素は借りたもので、保持している間は retain する
//! (get rule)。属性の読み取りに失敗したスロットには、`AXError` を持つ
//! `kAXValueAXErrorType` 型の `AXValue` が入っており、これをデータとして扱わず
//! デコードする。

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Once};

use async_trait::async_trait;
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeID, CFTypeRef, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use vsa_types::{
    AppOpener, CommandSink, ElementSource, ElementTable, ExecOutcome, Frame, HeldState, Mapping,
    OsEvent, ParsedCommand, SessionClock, StopFlag,
};

use crate::drive::{DriveExecCore, DriveSourceCore};
use crate::exec::{ExecCore, blocking};
use crate::node::{AttrValue, AxNode, ReadError};
use crate::table::{FullTree, SourceCore, WalkLimits};

type AXUIElementRef = CFTypeRef;
type AXError = i32;
const AX_SUCCESS: AXError = 0;
/// `kAXValueCGPointType`。
const AX_VALUE_CG_POINT: u32 = 1;
/// `kAXValueCGSizeType`。
const AX_VALUE_CG_SIZE: u32 = 2;
/// `kAXValueAXErrorType`。バッチ読み取りが、失敗した属性のスロットに入れる
/// プレースホルダ。
const AX_VALUE_AX_ERROR: u32 = 5;
/// `kAXErrorCannotComplete`。アプリが応答しなかった(ビジーまたはハング)。
const AX_ERROR_CANNOT_COMPLETE: AXError = -25204;
/// 1回の AX 呼び出しが、対象アプリを待ってから諦めるまでの秒数
/// (システムの既定は約6秒で、1ターンには長すぎる)。
const MESSAGING_TIMEOUT_S: f32 = 1.0;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCreateSystemWide() -> AXUIElementRef;
    fn AXUIElementGetTypeID() -> CFTypeID;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyMultipleAttributeValues(
        element: AXUIElementRef,
        attributes: CFArrayRef,
        options: u32,
        values: *mut CFArrayRef,
    ) -> AXError;
    fn AXUIElementCopyActionNames(element: AXUIElementRef, names: *mut CFArrayRef) -> AXError;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> AXError;
    fn AXUIElementIsAttributeSettable(
        element: AXUIElementRef,
        attribute: CFStringRef,
        settable: *mut u8,
    ) -> AXError;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> AXError;
    fn AXUIElementCopyElementAtPosition(
        application: AXUIElementRef,
        x: f32,
        y: f32,
        element: *mut AXUIElementRef,
    ) -> AXError;
    fn AXUIElementSetMessagingTimeout(element: AXUIElementRef, timeout: f32) -> AXError;
    fn AXUIElementGetPid(element: AXUIElementRef, pid: *mut i32) -> AXError;
    fn AXValueGetTypeID() -> CFTypeID;
    fn AXValueGetType(value: CFTypeRef) -> u32;
    fn AXValueGetValue(value: CFTypeRef, the_type: u32, value_ptr: *mut c_void) -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// +1 の参照(Create/Copy rule)の所有権を取る。null なら `None`。
fn own(raw: CFTypeRef) -> Option<CFType> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` は null でなく、その参照を1つ所有している(Create/Copy 関数から
    // 得たもの)。ラッパーは、まさにその1つの参照を解放する。
    Some(unsafe { CFType::wrap_under_create_rule(raw) })
}

/// 借りた参照を retain する(Get rule)。null なら `None`。
fn retain(raw: CFTypeRef) -> Option<CFType> {
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` は null でなく、この呼び出しの間は生きている(コンテナが生きている)。
    // ラッパーは自前の参照を1つ追加し、後で drop する。
    Some(unsafe { CFType::wrap_under_get_rule(raw) })
}

fn ax_element_type() -> CFTypeID {
    // SAFETY: 引数なし。定数を返す。
    unsafe { AXUIElementGetTypeID() }
}

fn ax_value_type() -> CFTypeID {
    // SAFETY: 引数なし。定数を返す。
    unsafe { AXValueGetTypeID() }
}

/// retain 済みの `AXUIElementRef`。
#[derive(Clone, Debug)]
pub(crate) struct AxRef(CFType);

// SAFETY: AXUIElementRef は不変の CF オブジェクトである。CF の retain/release は
// スレッドセーフで、Accessibility クライアントの呼び出しは対象プロセスにメッセージを
// 送るだけなので、どのスレッドからでも行える。
unsafe impl Send for AxRef {}
// SAFETY: 上と同じ。ラッパー自体を変更するメソッドはない。
unsafe impl Sync for AxRef {}

impl AxRef {
    /// CF オブジェクトは、本当に AXUIElement であるときだけ受け入れる。
    fn from_cf(obj: CFType) -> Option<Self> {
        (obj.type_of() == ax_element_type()).then_some(Self(obj))
    }

    fn raw(&self) -> AXUIElementRef {
        self.0.as_CFTypeRef()
    }

    /// プロセスのアプリケーション要素。作るときにプロセスの存在は確認しない。
    /// 存在しない場合は、その要素への読み取りが失敗するだけである。
    fn application(pid: i32) -> Option<Self> {
        // SAFETY: 引数は単なる値。結果は +1(Create rule)または null で、`own` が
        // どちらも扱う。
        let raw = unsafe { AXUIElementCreateApplication(pid) };
        own(raw).and_then(Self::from_cf)
    }

    /// 属性値を1つコピーする(+1 で、返すラッパーが所有する)。
    fn copy_attr(&self, name: &str) -> Option<CFType> {
        let key = CFString::new(name);
        let mut value: CFTypeRef = ptr::null();
        // SAFETY: `self.raw()` は `self` が retain している生きた AXUIElement で、
        // `key` は呼び出しの間生きており、`value` は有効な出力用ポインタである。
        let err = unsafe {
            AXUIElementCopyAttributeValue(self.raw(), key.as_concrete_TypeRef(), &mut value)
        };
        // 何が返ってきても、エラーの場合でも解放されるようにラップする。
        let owned = own(value);
        if err == AX_SUCCESS { owned } else { None }
    }

    /// バッチ読み取りの値。CF の型に従ってデコードする。
    fn decode(v: CFType) -> Result<AttrValue<Self>, ReadError> {
        if v.type_of() == ax_value_type() {
            return Ok(match ax_value_kind(&v) {
                AX_VALUE_CG_POINT => ax_value_get::<CGPoint>(&v, AX_VALUE_CG_POINT)
                    .map_or(AttrValue::Missing, |p| AttrValue::Point(p.x, p.y)),
                AX_VALUE_CG_SIZE => ax_value_get::<CGSize>(&v, AX_VALUE_CG_SIZE)
                    .map_or(AttrValue::Missing, |s| AttrValue::Size(s.width, s.height)),
                AX_VALUE_AX_ERROR => {
                    let code = ax_value_get::<AXError>(&v, AX_VALUE_AX_ERROR);
                    if code == Some(AX_ERROR_CANNOT_COMPLETE) {
                        return Err(ReadError::NotAnswering);
                    }
                    AttrValue::Missing
                }
                _ => AttrValue::Other,
            });
        }
        if v.type_of() == ax_element_type() {
            return Ok(Self::from_cf(v).map_or(AttrValue::Missing, AttrValue::Node));
        }
        if let Some(b) = v.downcast::<CFBoolean>() {
            return Ok(AttrValue::Bool(bool::from(b)));
        }
        if let Some(s) = v.downcast::<CFString>() {
            return Ok(AttrValue::Str(s.to_string()));
        }
        if let Some(n) = v.downcast::<CFNumber>() {
            return Ok(match (n.to_i64(), n.to_f64()) {
                (Some(i), _) => AttrValue::Int(i),
                (None, Some(f)) => AttrValue::Float(f),
                _ => AttrValue::Other,
            });
        }
        if let Some(arr) = v.downcast::<CFArray>() {
            return Ok(AttrValue::Nodes(
                arr.get_all_values()
                    .into_iter()
                    .filter_map(retain)
                    .filter_map(Self::from_cf)
                    .collect(),
            ));
        }
        Ok(AttrValue::Other)
    }

    fn cf_string(v: &CFType) -> Option<String> {
        if let Some(s) = v.downcast::<CFString>() {
            return Some(s.to_string());
        }
        let n = v.downcast::<CFNumber>()?;
        if let Some(i) = n.to_i64() {
            return Some(i.to_string());
        }
        n.to_f64().map(|f| f.to_string())
    }
}

/// 生きた `AXValue` の種類。
fn ax_value_kind(v: &CFType) -> u32 {
    // SAFETY: 呼び出し側が、`v` が生きた AXValue であることを確認している。
    unsafe { AXValueGetType(v.as_CFTypeRef()) }
}

/// 指定した種類(`CGPoint`、`CGSize`、`AXError`)の `AXValue` を `T` に読み込んだもの。
/// `v` がその種類の `AXValue` でなければ `None`。
fn ax_value_get<T: Copy + Default>(v: &CFType, kind: u32) -> Option<T> {
    if v.type_of() != ax_value_type() {
        return None;
    }
    let mut out = T::default();
    // SAFETY: `v` は生きた AXValue で、`out` は `kind` とレイアウトが一致する、正しく
    // アラインされた `T` である(CGPoint と CGSize は f64 が2つ、AXError は i32 で、
    // AX がそう書き込む)。値の種類が `kind` と違う場合、AXValueGetValue は 0 を返し、
    // 何も書き込まない。
    let ok = unsafe { AXValueGetValue(v.as_CFTypeRef(), kind, (&mut out as *mut T).cast()) };
    (ok != 0).then_some(out)
}

fn read_error(err: AXError) -> ReadError {
    if err == AX_ERROR_CANNOT_COMPLETE {
        ReadError::NotAnswering
    } else {
        ReadError::Failed
    }
}

impl AxNode for AxRef {
    fn read_attrs(&self, names: &[&str]) -> Result<Vec<AttrValue<Self>>, ReadError> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let keys: Vec<CFString> = names.iter().map(|n| CFString::new(n)).collect();
        let list = CFArray::from_CFTypes(&keys);
        let mut values: CFArrayRef = ptr::null();
        // SAFETY: `self.raw()` は `self` が retain している生きた AXUIElement で、
        // `list` は CFString の生きた CFArray で呼び出しより長く生きる。options の 0 は、
        // 失敗した属性ごとに、止まらずにエラーのプレースホルダを返すよう求める。
        // `values` は有効な出力用ポインタで、+1 の CFArray(Copy rule)を受け取るか、
        // null のままになる。
        let err = unsafe {
            AXUIElementCopyMultipleAttributeValues(
                self.raw(),
                list.as_concrete_TypeRef(),
                0,
                &mut values,
            )
        };
        // create rule で所有するので、エラーの場合でも解放される。
        let owned = own(values.cast());
        if err != AX_SUCCESS {
            return Err(read_error(err));
        }
        let arr = owned
            .and_then(|v| v.downcast::<CFArray>())
            .ok_or(ReadError::Failed)?;
        let mut out = Vec::with_capacity(names.len());
        // 要素は `arr` から借りたもの。`arr` が drop される前に、`retain` が自前の
        // 参照を取る。
        for raw in arr.get_all_values().into_iter().take(names.len()) {
            out.push(match retain(raw) {
                Some(v) => Self::decode(v)?,
                None => AttrValue::Missing,
            });
        }
        out.resize_with(names.len(), || AttrValue::Missing);
        Ok(out)
    }

    fn string_attr(&self, name: &str) -> Option<String> {
        let v = self.copy_attr(name)?;
        Self::cf_string(&v)
    }

    fn node_attr(&self, name: &str) -> Option<Self> {
        self.copy_attr(name).and_then(Self::from_cf)
    }

    fn nodes_attr(&self, name: &str) -> Vec<Self> {
        let Some(arr) = self.copy_attr(name).and_then(|v| v.downcast::<CFArray>()) else {
            return Vec::new();
        };
        arr.get_all_values()
            .into_iter()
            .filter_map(retain)
            .filter_map(Self::from_cf)
            .collect()
    }

    fn actions(&self) -> Vec<String> {
        let mut names: CFArrayRef = ptr::null();
        // SAFETY: `self.raw()` は生きており、`names` は有効な出力用ポインタである。
        let err = unsafe { AXUIElementCopyActionNames(self.raw(), &mut names) };
        let Some(owned) = own(names.cast()) else {
            return Vec::new();
        };
        if err != AX_SUCCESS {
            return Vec::new();
        }
        let Some(arr) = owned.downcast::<CFArray>() else {
            return Vec::new();
        };
        arr.get_all_values()
            .into_iter()
            .filter_map(retain)
            .filter_map(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .collect()
    }

    fn same_as(&self, other: &Self) -> bool {
        // CFType の等価性は CFEqual で、AX の要素を、対象プロセス内での同一性で
        // 比較する。
        self.0 == other.0
    }

    fn element_at(&self, x: f64, y: f64) -> Option<Self> {
        if !(x.is_finite() && y.is_finite()) {
            return None;
        }
        let mut out: AXUIElementRef = ptr::null();
        // SAFETY: `self.raw()` は生きており、`out` は有効な出力用ポインタである。
        // 結果は +1(Copy rule)または null である。
        let err =
            unsafe { AXUIElementCopyElementAtPosition(self.raw(), x as f32, y as f32, &mut out) };
        let owned = own(out);
        if err == AX_SUCCESS {
            owned.and_then(Self::from_cf)
        } else {
            None
        }
    }

    fn perform(&self, action: &str) -> bool {
        let name = CFString::new(action);
        // SAFETY: `self.raw()` と `name` は、呼び出しの間生きている。
        let err = unsafe { AXUIElementPerformAction(self.raw(), name.as_concrete_TypeRef()) };
        err == AX_SUCCESS
    }

    fn is_settable(&self, name: &str) -> bool {
        let key = CFString::new(name);
        let mut settable: u8 = 0;
        // SAFETY: `self.raw()` と `key` は生きており、`settable` は Boolean
        // (unsigned char)への有効な出力用ポインタである。
        let err = unsafe {
            AXUIElementIsAttributeSettable(self.raw(), key.as_concrete_TypeRef(), &mut settable)
        };
        err == AX_SUCCESS && settable != 0
    }

    fn set_bool(&self, name: &str, value: bool) -> bool {
        let key = CFString::new(name);
        let v = CFBoolean::from(value);
        // SAFETY: element、key、value は呼び出しの間、生きた CF オブジェクトである。
        // setter は所有権を取らない。
        let err = unsafe {
            AXUIElementSetAttributeValue(self.raw(), key.as_concrete_TypeRef(), v.as_CFTypeRef())
        };
        err == AX_SUCCESS
    }

    fn set_string(&self, name: &str, value: &str) -> bool {
        let key = CFString::new(name);
        let v = CFString::new(value);
        // SAFETY: element、key、value は呼び出しの間、生きた CF オブジェクトである。
        // setter は所有権を取らない。
        let err = unsafe {
            AXUIElementSetAttributeValue(self.raw(), key.as_concrete_TypeRef(), v.as_CFTypeRef())
        };
        err == AX_SUCCESS
    }
}

/// このプロセスの AX 呼び出しが、応答しないアプリでブロックする時間の上限を設定する。
/// システム全体の要素に一度だけ設定すると、それがこのプロセスのグローバルな既定に
/// なる。
fn set_messaging_timeout() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: 引数なし。結果は +1 または null である。
        let raw = unsafe { AXUIElementCreateSystemWide() };
        if let Some(system) = own(raw) {
            // SAFETY: `system` は呼び出しの間、生きた AXUIElement である。
            let _ = unsafe {
                AXUIElementSetMessagingTimeout(system.as_CFTypeRef(), MESSAGING_TIMEOUT_S)
            };
        }
    });
}

/// キーボードの焦点を持つアプリの pid。システム全体の要素の `AXFocusedApplication` を読む。
/// 前面のアプリを切り替えずにキーウィンドウになるパネルでは、前面のアプリと違う pid に
/// なる。Accessibility が許可されていないときや読めないときは `None`。
pub fn focused_app_pid() -> Option<i32> {
    set_messaging_timeout();
    // SAFETY: 引数なし。結果は +1 または null で、`own` がどちらも扱う。
    let raw = unsafe { AXUIElementCreateSystemWide() };
    let system = own(raw).and_then(AxRef::from_cf)?;
    let app = system
        .copy_attr("AXFocusedApplication")
        .and_then(AxRef::from_cf)?;
    let mut pid: i32 = 0;
    // SAFETY: `app` は呼び出しの間 retain している生きた AXUIElement で、`pid` は有効な
    // 出力用ポインタである。
    let err = unsafe { AXUIElementGetPid(app.raw(), &mut pid) };
    (err == AX_SUCCESS && pid > 0).then_some(pid)
}

/// 1つのアプリ(pid 指定)の要素テーブルを読み、最新テーブルの生きた要素を
/// [`BackgroundExecutor`] 向けに覚えておく。
pub struct AxElementSource {
    pid: i32,
    core: Arc<SourceCore<AxRef>>,
    /// source がなくなるとき、`AXManualAccessibility` を再びオフにする。
    _full_tree: Option<FullTree<AxRef>>,
}

impl std::fmt::Debug for AxElementSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AxElementSource")
            .field("pid", &self.pid)
            .finish_non_exhaustive()
    }
}

impl AxElementSource {
    /// アプリに、フルの accessibility ツリーを構築するよう求めることもする
    /// (`AXManualAccessibility`。Electron と Chromium のアプリ向け)。`table::FullTree` を
    /// 参照。この書き込みはツリーを読めるようにするだけで、実行が live かどうかに
    /// かかわらず行う。source が drop されたときに元に戻す(アプリがもともとオンに
    /// していた場合を除く)。
    pub fn new(pid: i32) -> Self {
        set_messaging_timeout();
        let app = AxRef::application(pid);
        let full_tree = app.as_ref().map(FullTree::request);
        Self {
            pid,
            core: Arc::new(SourceCore::new(
                app,
                WalkLimits::default().with_env_max_elements(),
            )),
            _full_tree: full_tree,
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl ElementSource for AxElementSource {
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>> {
        let core = Arc::clone(&self.core);
        let mapping = Mapping::for_frame(frame);
        let seq = frame.seq;
        let table = blocking(move || core.read(mapping, seq)).await.flatten()?;
        table.fits(frame).then_some(table)
    }

    /// 軽い。AX 呼び出しも走査もしない。`#N` はこのテーブルに対して解決される。
    fn latest(&self) -> Option<Arc<ElementTable>> {
        self.core.latest().map(|stored| Arc::clone(&stored.table))
    }
}

/// Background モード。ユーザーのポインタを動かしたりフォーカスを奪ったりせずに、
/// 対象アプリを操作する。まず accessibility を使い、それでできないことは `fallback` の
/// sink に回す。クレートのドキュメントを参照。
pub struct BackgroundExecutor {
    pid: i32,
    core: ExecCore<AxRef>,
}

impl BackgroundExecutor {
    /// `fallback` は、accessibility でできないことを実行する。CLI は
    /// `PostTarget::Process(pid)` に post するイベント executor を渡す。`source` は
    /// 同じアプリを読むものでなければならない(その最新テーブルが `#N` を解決する)。
    /// `live == false` のときは、accessibility の経路は判断するだけで実行せず
    /// (`Via::DryRun`)、`open` は名前を解決するだけで、`fallback` も live であっては
    /// ならない。
    pub fn new(
        pid: i32,
        fallback: Box<dyn CommandSink>,
        source: Arc<AxElementSource>,
        opener: Arc<dyn AppOpener>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        set_messaging_timeout();
        Self {
            pid,
            core: ExecCore::new(
                Arc::clone(&source.core),
                fallback,
                opener,
                clock,
                stop,
                live,
            ),
        }
    }

    /// `front` が、対象アプリが最前面のアプリだと言わない限り、ピクセルのポインタ press
    /// (スクリーンショット座標での `click`、`double`、`drag`、`hold mouse`)をすべて
    /// 失敗させる。スクリーンショット、つまりプランナーと安全チェックが見ているのは、
    /// その点で最前面にあるアプリであり、対象アプリではないため。`front` は最前面の
    /// アプリの pid を返す(`None` は判別不能で、これも失敗させる)。要素コマンド
    /// (`press #N`)は影響を受けない。
    pub fn with_front_check(mut self, front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self {
        self.core.set_front_check(self.pid, front);
        self
    }

    /// 対象アプリのプロセス ID。
    pub fn pid(&self) -> i32 {
        self.pid
    }
}

#[async_trait]
impl CommandSink for BackgroundExecutor {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        self.core.execute(cmd, frame).await
    }

    fn held(&self) -> HeldState {
        self.core.held()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        self.core.release_all()
    }
}

/// Drive モード。最前面にあるアプリの要素テーブルを、毎ターン読み直す。`front` は
/// 最前面のアプリの pid を返す。そのアプリが読んではいけないもの(エージェントを
/// ホストするアプリやターミナル)または不明の場合は `None`。新しいアプリごとに
/// フルツリーを要求し(`AXManualAccessibility`。Chromium と Electron 向け)、別の
/// アプリが最前面に来たら元に戻す。
pub struct DriveElementSource {
    core: Arc<DriveSourceCore<AxRef>>,
}

impl DriveElementSource {
    pub fn new(front: Arc<dyn Fn() -> Option<i32> + Send + Sync>) -> Self {
        set_messaging_timeout();
        Self {
            core: Arc::new(DriveSourceCore::new(
                front,
                Arc::new(AxRef::application),
                WalkLimits::drive().with_env_max_elements(),
            )),
        }
    }

    /// 最後にテーブルを読んだアプリの pid。
    pub fn pid(&self) -> Option<i32> {
        self.core.pid()
    }

    /// アプリを手放し、頼んだフルツリーを元に戻す。ブロックする呼び出しである。
    pub fn release(&self) {
        self.core.release();
    }

    /// 最前面のアプリの、キーボードの焦点を持つ入力欄(役割と名前だけで、値は読まない)。
    /// 読めないときは `None`。ブロックする呼び出しである。
    pub fn focused_field(&self) -> Option<vsa_types::FocusedField> {
        let mut field = self.core.focused_field()?;
        // 読んだあとに確かめる。前面のアプリを切り替えないパネルがキーを受けていれば、
        // 読んだ欄には届かない。macOS が答えないことがあり（kAXErrorCannotComplete）、
        // そのときは前面のアプリに届くとみなす。
        let read_from = self.core.pid();
        field.keyboard_pid = match focused_app_pid() {
            Some(p) if Some(p) != read_from => None,
            _ => read_from,
        };
        Some(field)
    }
}

#[async_trait]
impl ElementSource for DriveElementSource {
    async fn table_for(&self, frame: &Frame) -> Option<Arc<ElementTable>> {
        let core = Arc::clone(&self.core);
        let mapping = Mapping::for_frame(frame);
        let seq = frame.seq;
        let table = blocking(move || core.read(mapping, seq)).await.flatten()?;
        table.fits(frame).then_some(table)
    }

    fn latest(&self) -> Option<Arc<ElementTable>> {
        self.core.latest().map(|stored| Arc::clone(&stored.table))
    }
}

/// Drive モード。`#N` コマンドを実際のポインタとキーボードで実行する(何も押下されて
/// いなければ、普通のコントロールには AXPress)。それ以外はすべて drive 用イベント
/// executor である `fallback` に渡す。`source` が `#N` を解決する。
pub struct DriveExecutor {
    core: DriveExecCore<AxRef>,
}

impl DriveExecutor {
    pub fn new(
        fallback: Box<dyn CommandSink>,
        source: Arc<DriveElementSource>,
        clock: SessionClock,
        stop: StopFlag,
        live: bool,
    ) -> Self {
        set_messaging_timeout();
        Self {
            core: DriveExecCore::new(Arc::clone(&source.core), fallback, clock, stop, live),
        }
    }
}

#[async_trait]
impl CommandSink for DriveExecutor {
    async fn execute(&mut self, cmd: &ParsedCommand, frame: Option<&Frame>) -> ExecOutcome {
        self.core.execute(cmd, frame).await
    }

    fn held(&self) -> HeldState {
        self.core.held()
    }

    fn release_all(&mut self) -> Vec<OsEvent> {
        self.core.release_all()
    }
}

/// このプロセスが Accessibility を使えるか。`prompt` が真のときは、使えない場合に
/// macOS が「システム設定で許可」のダイアログを表示する。
pub fn is_trusted(prompt: bool) -> bool {
    // SAFETY: 不変のフレームワーク定数(CFStringRef)を読むだけである。
    let key_raw = unsafe { kAXTrustedCheckOptionPrompt };
    let Some(key) = retain(key_raw.cast()) else {
        return false;
    };
    let value = CFBoolean::from(prompt).as_CFType();
    let options = CFDictionary::from_CFType_pairs(&[(key, value)]);
    // SAFETY: `options` は呼び出しの間、生きた CFDictionary である。
    let trusted = unsafe { AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) };
    trusted != 0
}
