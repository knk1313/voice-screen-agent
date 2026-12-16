//! テスト用のメモリ上の accessibility ツリー。属性の要求をすべて記録する(バッチの
//! 要求は1回の呼び出しとして記録する)ので、テストは何を読んだか(読まなかったか)と、
//! 1回の読み取りでプロセス間呼び出しが何回あったかを証明できる。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::node::{AttrValue, AxNode, GlobalRect, ReadError, attr};

#[derive(Clone, Debug, Default)]
pub(crate) struct NodeSpec {
    strings: HashMap<String, String>,
    bools: HashMap<String, bool>,
    frame: Option<GlobalRect>,
    actions: Vec<String>,
    settable: HashSet<String>,
    /// `AXSelectedText` を設定すると値に追記される(本物のフィールドと同様)。
    insert_applies: bool,
    /// `AXValue` を設定すると値が変わる。
    value_applies: bool,
    /// このノードの読み取りはすべて "cannot complete" で失敗する(ハングしたアプリ)。
    not_answering: bool,
    /// このノードの読み取りはすべて、この時間がかかる。
    delay: Option<Duration>,
}

impl NodeSpec {
    pub fn new(role: &str) -> Self {
        let mut s = Self::default();
        s.strings.insert(attr::ROLE.into(), role.into());
        s
    }
    fn string(mut self, k: &str, v: &str) -> Self {
        self.strings.insert(k.into(), v.into());
        self
    }
    pub fn subrole(self, v: &str) -> Self {
        self.string(attr::SUBROLE, v)
    }
    pub fn title(self, v: &str) -> Self {
        self.string(attr::TITLE, v)
    }
    pub fn description(self, v: &str) -> Self {
        self.string(attr::DESCRIPTION, v)
    }
    pub fn placeholder(self, v: &str) -> Self {
        self.string(attr::PLACEHOLDER, v)
    }
    pub fn value(self, v: &str) -> Self {
        self.string(attr::VALUE, v)
    }
    /// 任意の boolean 属性。
    pub fn flag(mut self, k: &str, v: bool) -> Self {
        self.bools.insert(k.into(), v);
        self
    }
    pub fn enabled(mut self, v: bool) -> Self {
        self.bools.insert(attr::ENABLED.into(), v);
        self
    }
    pub fn frame(mut self, x: f64, y: f64, w: f64, h: f64) -> Self {
        self.frame = Some(GlobalRect::new(x, y, w, h));
        self
    }
    pub fn action(mut self, a: &str) -> Self {
        self.actions.push(a.into());
        self
    }
    pub fn settable(mut self, a: &str) -> Self {
        self.settable.insert(a.into());
        self
    }
    /// 値全体は書き込めるが、選択範囲は書き込めないフィールド。
    pub fn value_writable(self) -> Self {
        let mut s = self.settable(attr::VALUE);
        s.value_applies = true;
        s
    }
    /// selected-text と value の書き込みが反映されるテキストフィールド。
    pub fn editable(self) -> Self {
        let mut s = self
            .settable(attr::SELECTED_TEXT)
            .settable(attr::VALUE)
            .settable(attr::FOCUSED);
        s.insert_applies = true;
        s.value_applies = true;
        s
    }
}

#[derive(Debug, Default)]
struct Data {
    spec: NodeSpec,
    nodes: HashMap<String, usize>,
    children: Vec<usize>,
    windows: Vec<usize>,
    parent: Option<usize>,
    hit: Option<usize>,
}

#[derive(Debug, Default)]
struct Inner {
    nodes: Vec<Option<Data>>,
    requests: Vec<(usize, String)>,
    /// プロセス間呼び出し1回につき1エントリ。単一の読み取りもバッチも同じ扱い。
    calls: Vec<(usize, Vec<String>)>,
    performed: Vec<(usize, String)>,
    sets: Vec<(usize, String, String)>,
    focused: Option<usize>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct FakeTree {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Clone, Debug)]
pub(crate) struct FakeNode {
    inner: Arc<Mutex<Inner>>,
    id: usize,
}

impl FakeNode {
    pub fn id(&self) -> usize {
        self.id
    }
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl FakeTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&self, spec: NodeSpec) -> usize {
        let mut g = lock(&self.inner);
        g.nodes.push(Some(Data {
            spec,
            ..Data::default()
        }));
        g.nodes.len() - 1
    }

    pub fn node(&self, id: usize) -> FakeNode {
        FakeNode {
            inner: Arc::clone(&self.inner),
            id,
        }
    }

    fn with<R>(&self, id: usize, f: impl FnOnce(&mut Data) -> R) -> Option<R> {
        let mut g = lock(&self.inner);
        g.nodes.get_mut(id).and_then(Option::as_mut).map(f)
    }

    pub fn set_children(&self, parent: usize, kids: &[usize]) {
        self.with(parent, |d| d.children = kids.to_vec());
        for k in kids {
            self.with(*k, |d| d.parent = Some(parent));
        }
    }

    pub fn set_windows(&self, app: usize, wins: &[usize]) {
        self.with(app, |d| d.windows = wins.to_vec());
        for w in wins {
            self.with(*w, |d| d.parent = Some(app));
        }
    }

    pub fn set_node_attr(&self, id: usize, name: &str, target: usize) {
        self.with(id, |d| d.nodes.insert(name.into(), target));
    }

    pub fn set_hit(&self, app: usize, target: usize) {
        self.with(app, |d| d.hit = Some(target));
    }

    pub fn set_string(&self, id: usize, name: &str, value: &str) {
        self.with(id, |d| d.spec.strings.insert(name.into(), value.into()));
    }

    pub fn set_frame(&self, id: usize, x: f64, y: f64, w: f64, h: f64) {
        self.with(id, |d| d.spec.frame = Some(GlobalRect::new(x, y, w, h)));
    }

    /// `id` の読み取りをすべて、ハングしたアプリのように失敗させる。
    pub fn set_not_answering(&self, id: usize) {
        self.with(id, |d| d.spec.not_answering = true);
    }

    /// `id` の読み取りをすべて `delay` かかるようにする。
    pub fn set_delay(&self, id: usize, delay: Duration) {
        self.with(id, |d| d.spec.delay = Some(delay));
    }

    pub fn set_focused(&self, id: Option<usize>) {
        lock(&self.inner).focused = id;
    }

    pub fn remove(&self, id: usize) {
        if let Some(slot) = lock(&self.inner).nodes.get_mut(id) {
            *slot = None;
        }
    }

    pub fn string(&self, id: usize, name: &str) -> Option<String> {
        self.with(id, |d| d.spec.strings.get(name).cloned())
            .flatten()
    }

    pub fn requests_for(&self, id: usize) -> Vec<String> {
        lock(&self.inner)
            .requests
            .iter()
            .filter(|(n, _)| *n == id)
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// `id` に対して行ったプロセス間呼び出し。それぞれ、要求した属性名で表す
    /// (単一の読み取りは名前1つ)。
    pub fn calls_for(&self, id: usize) -> Vec<Vec<String>> {
        lock(&self.inner)
            .calls
            .iter()
            .filter(|(n, _)| *n == id)
            .map(|(_, a)| a.clone())
            .collect()
    }

    /// これまでのプロセス間呼び出しすべて。
    pub fn call_count(&self) -> usize {
        lock(&self.inner).calls.len()
    }

    pub fn value_requested(&self, id: usize) -> bool {
        self.requests_for(id).iter().any(|a| a == attr::VALUE)
    }

    pub fn performed(&self) -> Vec<(usize, String)> {
        lock(&self.inner).performed.clone()
    }

    pub fn sets(&self) -> Vec<(usize, String, String)> {
        lock(&self.inner).sets.clone()
    }

    pub fn find(&self, key: &str, value: &str) -> usize {
        lock(&self.inner)
            .nodes
            .iter()
            .position(|d| {
                d.as_ref()
                    .is_some_and(|d| d.spec.strings.get(key).is_some_and(|v| v == value))
            })
            .unwrap_or(usize::MAX)
    }

    pub fn find_by_subrole(&self, v: &str) -> usize {
        self.find(attr::SUBROLE, v)
    }

    pub fn find_by_title(&self, v: &str) -> usize {
        self.find(attr::TITLE, v)
    }
}

impl FakeNode {
    fn read<R>(&self, what: &str, f: impl FnOnce(&Data, Option<usize>) -> R) -> Option<R> {
        let mut g = lock(&self.inner);
        g.requests.push((self.id, what.to_owned()));
        g.calls.push((self.id, vec![what.to_owned()]));
        let focused = g.focused;
        g.nodes
            .get(self.id)
            .and_then(Option::as_ref)
            .filter(|d| !d.spec.not_answering)
            .map(|d| f(d, focused))
    }

    /// 1つの属性の値。本物のバッチ呼び出しがデコードするのと同じ形にする。要素の
    /// ハンドルは存在確認をせずに作り、`read_attrs` が、削除されたノードのものを
    /// 取り除く。
    fn value_of(&self, d: &Data, focused: Option<usize>, name: &str) -> AttrValue<Self> {
        let node =
            |id: Option<usize>| id.map_or(AttrValue::Missing, |i| AttrValue::Node(self.other(i)));
        let nodes = |ids: &[usize]| AttrValue::Nodes(ids.iter().map(|i| self.other(*i)).collect());
        match name {
            attr::POSITION => d
                .spec
                .frame
                .map_or(AttrValue::Missing, |r| AttrValue::Point(r.x, r.y)),
            attr::SIZE => d
                .spec
                .frame
                .map_or(AttrValue::Missing, |r| AttrValue::Size(r.w, r.h)),
            attr::CHILDREN => nodes(&d.children),
            attr::WINDOWS => nodes(&d.windows),
            attr::PARENT => node(d.parent),
            attr::FOCUSED_ELEMENT => node(focused),
            attr::FOCUSED => AttrValue::Bool(focused == Some(self.id)),
            // 本物のテキスト要素と同じく、その値の長さ。
            attr::NUMBER_OF_CHARACTERS => d
                .spec
                .strings
                .get(attr::VALUE)
                .map_or(AttrValue::Missing, |v| {
                    AttrValue::Int(i64::try_from(v.chars().count()).unwrap_or(i64::MAX))
                }),
            _ => {
                if let Some(s) = d.spec.strings.get(name) {
                    AttrValue::Str(s.clone())
                } else if let Some(b) = d.spec.bools.get(name) {
                    AttrValue::Bool(*b)
                } else {
                    node(d.nodes.get(name).copied())
                }
            }
        }
    }

    fn other(&self, id: usize) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            id,
        }
    }

    fn exists(&self, id: usize) -> bool {
        lock(&self.inner).nodes.get(id).is_some_and(Option::is_some)
    }
}

impl AxNode for FakeNode {
    fn read_attrs(&self, names: &[&str]) -> Result<Vec<AttrValue<Self>>, ReadError> {
        let delay = {
            let mut g = lock(&self.inner);
            for n in names {
                g.requests.push((self.id, (*n).to_owned()));
            }
            g.calls
                .push((self.id, names.iter().map(|n| (*n).to_owned()).collect()));
            g.nodes
                .get(self.id)
                .and_then(Option::as_ref)
                .and_then(|d| d.spec.delay)
        };
        if let Some(d) = delay {
            std::thread::sleep(d);
        }
        let g = lock(&self.inner);
        let focused = g.focused;
        let Some(d) = g.nodes.get(self.id).and_then(Option::as_ref) else {
            return Err(ReadError::Failed);
        };
        if d.spec.not_answering {
            return Err(ReadError::NotAnswering);
        }
        let alive: Vec<bool> = g.nodes.iter().map(Option::is_some).collect();
        let out = names
            .iter()
            .map(|n| self.value_of(d, focused, n))
            .map(|v| match v {
                AttrValue::Node(n) if !alive.get(n.id).copied().unwrap_or(false) => {
                    AttrValue::Missing
                }
                AttrValue::Nodes(v) => AttrValue::Nodes(
                    v.into_iter()
                        .filter(|n| alive.get(n.id).copied().unwrap_or(false))
                        .collect(),
                ),
                other => other,
            })
            .collect();
        Ok(out)
    }

    fn string_attr(&self, name: &str) -> Option<String> {
        self.read(name, |d, _| d.spec.strings.get(name).cloned())
            .flatten()
    }

    fn node_attr(&self, name: &str) -> Option<Self> {
        let id = self
            .read(name, |d, focused| match name {
                attr::PARENT => d.parent,
                attr::FOCUSED_ELEMENT => focused,
                _ => d.nodes.get(name).copied(),
            })
            .flatten()?;
        self.exists(id).then(|| self.other(id))
    }

    fn nodes_attr(&self, name: &str) -> Vec<Self> {
        let ids = self
            .read(name, |d, _| match name {
                attr::CHILDREN => d.children.clone(),
                attr::WINDOWS => d.windows.clone(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        ids.into_iter()
            .filter(|i| self.exists(*i))
            .map(|i| self.other(i))
            .collect()
    }

    fn actions(&self) -> Vec<String> {
        self.read("AXActions", |d, _| d.spec.actions.clone())
            .unwrap_or_default()
    }

    fn same_as(&self, other: &Self) -> bool {
        self.id == other.id && Arc::ptr_eq(&self.inner, &other.inner)
    }

    fn element_at(&self, _x: f64, _y: f64) -> Option<Self> {
        let id = self.read("hit-test", |d, _| d.hit).flatten()?;
        self.exists(id).then(|| self.other(id))
    }

    fn perform(&self, action: &str) -> bool {
        let mut g = lock(&self.inner);
        let ok = g
            .nodes
            .get(self.id)
            .and_then(Option::as_ref)
            .is_some_and(|d| d.spec.actions.iter().any(|a| a == action));
        if ok {
            g.performed.push((self.id, action.to_owned()));
        }
        ok
    }

    fn is_settable(&self, name: &str) -> bool {
        self.read(&format!("settable:{name}"), |d, _| {
            d.spec.settable.contains(name)
        })
        .unwrap_or(false)
    }

    fn set_bool(&self, name: &str, value: bool) -> bool {
        let mut g = lock(&self.inner);
        let ok = g
            .nodes
            .get(self.id)
            .and_then(Option::as_ref)
            .is_some_and(|d| d.spec.settable.contains(name));
        if ok {
            g.sets.push((self.id, name.to_owned(), value.to_string()));
            if name == attr::FOCUSED && value {
                g.focused = Some(self.id);
            }
        }
        ok
    }

    fn set_string(&self, name: &str, value: &str) -> bool {
        let mut g = lock(&self.inner);
        let id = self.id;
        g.sets.push((id, name.to_owned(), value.to_owned()));
        let Some(d) = g.nodes.get_mut(id).and_then(Option::as_mut) else {
            return false;
        };
        if !d.spec.settable.contains(name) {
            return false;
        }
        if name == attr::SELECTED_TEXT && d.spec.insert_applies {
            let v = d.spec.strings.entry(attr::VALUE.into()).or_default();
            v.push_str(value);
        } else if name == attr::VALUE && d.spec.value_applies {
            d.spec.strings.insert(attr::VALUE.into(), value.into());
        }
        true
    }
}
