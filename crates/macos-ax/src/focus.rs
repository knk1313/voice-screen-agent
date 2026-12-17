//! キーボードの焦点を持つ入力欄を、安全ゲートの分類の材料（[`FocusedField`]）に読む。
//! 値（打ったテキスト）は読まない。読むのは役割と名前の属性だけである。

use vsa_types::{FieldFrame, FocusedField};

use crate::node::{AttrValue, AxNode, attr, frame_from};

const MAX_PART_CHARS: usize = 200;

/// 焦点の要素から読んだ生の属性。
#[derive(Clone, Debug, Default)]
pub(crate) struct RawFocus {
    pub role: Option<String>,
    pub subrole: Option<String>,
    pub role_description: Option<String>,
    pub title: Option<String>,
    /// 欄の名前を示す別の要素（`AXTitleUIElement`）の文字。
    pub title_element: Option<String>,
    /// ラベルの要素はあるが、文字を読めなかった。何の欄かわからない。
    pub label_unreadable: bool,
    pub description: Option<String>,
    pub placeholder: Option<String>,
    pub identifier: Option<String>,
    pub frame: Option<FieldFrame>,
}

fn clean(v: Option<String>) -> Option<String> {
    let t = v?.trim().chars().take(MAX_PART_CHARS).collect::<String>();
    (!t.is_empty()).then_some(t)
}

pub(crate) fn map_focus(raw: RawFocus) -> Option<FocusedField> {
    let role = clean(raw.role)?;
    let mut parts: Vec<String> = Vec::new();
    let names = [raw.title, raw.title_element, raw.description].map(clean);
    let named = !raw.label_unreadable && names.iter().any(Option::is_some);
    for part in names.into_iter().chain([clean(raw.placeholder)]).flatten() {
        if !parts.contains(&part) {
            parts.push(part);
        }
    }
    Some(FocusedField {
        role,
        subrole: clean(raw.subrole),
        role_description: clean(raw.role_description),
        label: (!parts.is_empty()).then(|| parts.join(" / ")),
        named,
        identifier: clean(raw.identifier),
        keyboard_pid: None,
        frame: raw.frame,
    })
}

/// アプリ要素の `AXFocusedUIElement` を読む。読めない、焦点がない、役割が読めない
/// ときは `None`。
pub(crate) fn read_focused_field<N: AxNode>(app: &N) -> Option<FocusedField> {
    let element = app.node_attr(attr::FOCUSED_ELEMENT)?;
    let mut v = element
        .read_attrs(&[
            attr::ROLE,
            attr::SUBROLE,
            attr::ROLE_DESCRIPTION,
            attr::TITLE,
            attr::DESCRIPTION,
            attr::PLACEHOLDER,
            attr::IDENTIFIER,
            attr::POSITION,
            attr::SIZE,
            attr::TITLE_UI_ELEMENT,
        ])
        .ok()?
        .into_iter();
    let mut next = || v.next().and_then(|a| a.text());
    let mut raw = RawFocus {
        role: next(),
        subrole: next(),
        role_description: next(),
        title: next(),
        title_element: None,
        label_unreadable: false,
        description: next(),
        placeholder: next(),
        identifier: next(),
        frame: None,
    };
    let (pos, size) = (v.next(), v.next());
    raw.frame = match (pos, size) {
        (Some(p), Some(s)) => frame_of(&p, &s),
        _ => None,
    };
    if let Some(label) = v.next().and_then(AttrValue::into_node) {
        raw.title_element = label_text(&label);
        raw.label_unreadable = raw.title_element.is_none();
    }
    map_focus(raw)
}

/// ラベルの要素の文字。値を読むのは、打ち込めない静的な文字のときだけ。
fn label_text<N: AxNode>(label: &N) -> Option<String> {
    let mut v = label
        .read_attrs(&[attr::ROLE, attr::TITLE, attr::DESCRIPTION])
        .ok()?
        .into_iter()
        .map(|a| a.text());
    let role = v.next().flatten();
    let filled = |t: &String| !t.trim().is_empty();
    let name = v.flatten().find(filled);
    if name.is_some() || role.as_deref() != Some("AXStaticText") {
        return name;
    }
    label
        .read_attrs(&[attr::VALUE])
        .ok()?
        .into_iter()
        .next()?
        .text()
        .filter(filled)
}

fn frame_of<N>(pos: &AttrValue<N>, size: &AttrValue<N>) -> Option<FieldFrame> {
    let r = frame_from(pos, size)?;
    Some(FieldFrame {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeTree, NodeSpec};

    fn raw(role: &str) -> RawFocus {
        RawFocus {
            role: Some(role.to_owned()),
            ..RawFocus::default()
        }
    }

    #[test]
    fn a_search_field_keeps_its_subrole_and_placeholder() {
        let f = map_focus(RawFocus {
            subrole: Some("AXSearchField".to_owned()),
            placeholder: Some("Search".to_owned()),
            ..raw("AXTextField")
        })
        .expect("field");
        assert_eq!(f.role, "AXTextField");
        assert_eq!(f.subrole.as_deref(), Some("AXSearchField"));
        assert_eq!(f.label.as_deref(), Some("Search"));
    }

    #[test]
    fn chromes_address_bar_is_labelled_by_its_description() {
        let f = map_focus(RawFocus {
            description: Some("Address and search bar".to_owned()),
            role_description: Some("text field".to_owned()),
            ..raw("AXTextField")
        })
        .expect("field");
        assert_eq!(f.label.as_deref(), Some("Address and search bar"));
        assert_eq!(f.role_description.as_deref(), Some("text field"));
    }

    #[test]
    fn a_compose_box_keeps_every_name_so_the_writing_words_are_seen() {
        let f = map_focus(RawFocus {
            title: Some("Search".to_owned()),
            placeholder: Some("Write a message".to_owned()),
            ..raw("AXTextArea")
        })
        .expect("field");
        assert_eq!(f.label.as_deref(), Some("Search / Write a message"));
    }

    #[test]
    fn missing_or_blank_attributes_become_none() {
        let f = map_focus(RawFocus {
            subrole: Some("  ".to_owned()),
            title: Some(String::new()),
            ..raw("AXTextField")
        })
        .expect("field");
        assert_eq!(f.subrole, None);
        assert_eq!(f.label, None);
        assert_eq!(f.identifier, None);
    }

    #[test]
    fn a_focused_element_without_a_role_is_unknown() {
        assert!(map_focus(RawFocus::default()).is_none());
        assert!(map_focus(raw(" ")).is_none());
    }

    #[test]
    fn duplicate_names_are_listed_once_and_long_ones_are_cut() {
        let f = map_focus(RawFocus {
            title: Some("Search".to_owned()),
            description: Some("Search".to_owned()),
            placeholder: Some("x".repeat(500)),
            ..raw("AXTextField")
        })
        .expect("field");
        let label = f.label.expect("label");
        assert_eq!(label.chars().count(), "Search / ".len() + MAX_PART_CHARS);
    }

    #[test]
    fn the_reader_takes_the_apps_focused_element_and_never_asks_for_the_value() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let field = tree.add(
            NodeSpec::new("AXTextField")
                .subrole("AXSearchField")
                .placeholder("Search")
                .value("secret words"),
        );
        tree.set_string(field, "AXIdentifier", "q");
        tree.set_string(field, "AXRoleDescription", "search text field");
        tree.set_focused(Some(field));
        let f = read_focused_field(&tree.node(app)).expect("field");
        assert_eq!(f.frame, None);
        assert_eq!(f.subrole.as_deref(), Some("AXSearchField"));
        assert_eq!(f.identifier.as_deref(), Some("q"));
        assert_eq!(f.role_description.as_deref(), Some("search text field"));
        assert!(!tree.value_requested(field));
    }

    #[test]
    fn no_focused_element_or_a_hung_app_reads_as_unknown() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        assert!(read_focused_field(&tree.node(app)).is_none());
        let field = tree.add(NodeSpec::new("AXTextField"));
        tree.set_focused(Some(field));
        tree.set_not_answering(field);
        assert!(read_focused_field(&tree.node(app)).is_none());
    }

    #[test]
    fn the_reader_returns_the_fields_position_and_size_in_the_same_batched_read() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let field = tree.add(
            NodeSpec::new("AXTextField")
                .frame(10.0, 20.0, 300.0, 40.0)
                .value("secret"),
        );
        tree.set_focused(Some(field));
        let f = read_focused_field(&tree.node(app)).expect("field");
        assert_eq!(
            f.frame,
            Some(FieldFrame {
                x: 10.0,
                y: 20.0,
                w: 300.0,
                h: 40.0
            })
        );
        assert_eq!(tree.calls_for(field).len(), 1);
        assert!(!tree.value_requested(field));
    }

    #[test]
    fn a_separate_label_element_names_the_field_and_a_placeholder_alone_does_not() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let field = tree.add(NodeSpec::new("AXTextField").placeholder("Enter here"));
        tree.set_focused(Some(field));
        let f = read_focused_field(&tree.node(app)).expect("field");
        assert!(!f.named);
        let label = tree.add(NodeSpec::new("AXStaticText").value("Password"));
        tree.set_node_attr(field, "AXTitleUIElement", label);
        let f = read_focused_field(&tree.node(app)).expect("field");
        assert!(f.named);
        assert_eq!(f.label.as_deref(), Some("Password / Enter here"));
    }

    #[test]
    fn a_label_element_without_readable_text_leaves_the_field_unnamed() {
        let tree = FakeTree::new();
        let app = tree.add(NodeSpec::new("AXApplication"));
        let field = tree.add(NodeSpec::new("AXTextField"));
        tree.set_string(field, "AXDescription", "Enter value");
        tree.set_focused(Some(field));
        assert!(read_focused_field(&tree.node(app)).expect("field").named);
        let label = tree.add(NodeSpec::new("AXGroup"));
        tree.set_node_attr(field, "AXTitleUIElement", label);
        assert!(!read_focused_field(&tree.node(app)).expect("field").named);
    }
}
