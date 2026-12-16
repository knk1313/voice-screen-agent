//! [`Scene`] を、1つの画面向けの単純な描画操作に変換する。
//!
//! プラットフォームに依存しない。AppKit のビューは、この操作が指示する場所で線を引き、
//! 塗り、テキストを描くだけである。インクはそれが重なるすべての画面に描く(矢印が
//! ディスプレイの境界をまたげるようにするため)。マーカーのテキストの pill と状態行は
//! 1つの画面だけに出し、その画面の内側に収める。

use vsa_types::{AgentState, GlobalPoint, Ink};

use crate::scene::Scene;
use crate::screens::{LocalPoint, ScreenGeom, screen_index_for};

/// オーバーレイのすべてのテキストのフォントサイズ(ポイント)。
pub const FONT_SIZE: f64 = 12.0;
/// テキスト pill 内の水平/垂直のパディング。
pub const PILL_PAD_X: f64 = 9.0;
pub const PILL_PAD_Y: f64 = 4.0;
/// 積み重ねた pill の間隔。
pub const PILL_GAP: f64 = 6.0;
/// pill を画面の端からこの距離だけ離す。
pub const EDGE_MARGIN: f64 = 8.0;
/// pill はマーカーの右と下から、この距離だけ離して始める。
pub const MARKER_OFFSET: f64 = 16.0;
/// マーカーがない場合、状態の積み重ねは、メイン画面の上端からこの距離だけ下に置く
/// (メニューバーを避ける)。
pub const TOP_INSET: f64 = 44.0;
/// マーカーのリングの半径。
pub const MARKER_RADIUS: f64 = 9.0;
/// 矢印の頭の長さ。
pub const ARROW_HEAD: f64 = 14.0;
/// インクが画面に触れているかを判定するときの、周囲の余白。
const CULL_MARGIN: f64 = 24.0;

/// テキスト pill の用途。レンダラはこれから色を選ぶ。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillKind {
    /// マーカーのラベル。
    Label,
    /// 状態行。
    State(AgentState),
    /// 直近の `say` テキスト。
    Say,
}

/// 1つの画面のローカルな flipped 座標での、1回の描画操作。
#[derive(Clone, Debug, PartialEq)]
pub enum DrawOp {
    /// 線で描いた円(インク)。
    Circle { center: LocalPoint, radius: f64 },
    /// 半透明で輪郭つきの角丸矩形(インク)。
    Highlight {
        origin: LocalPoint,
        width: f64,
        height: f64,
    },
    /// `from` から `shaft_end` までの線と、塗りつぶした三角形 `head`。
    Arrow {
        from: LocalPoint,
        shaft_end: LocalPoint,
        head: [LocalPoint; 3],
    },
    /// `center` を中心とするターゲットマーカー(点つきのリング)。
    Marker { center: LocalPoint },
    /// テキスト1行を載せた角丸の pill。`text_origin` はテキストの左上。
    Pill {
        origin: LocalPoint,
        width: f64,
        height: f64,
        text: String,
        text_origin: LocalPoint,
        kind: PillKind,
    },
}

/// `screens` の画面 `index`(index 0 がメインディスプレイ)向けに `scene` をレイアウトする。
/// `measure` は、[`FONT_SIZE`] でのテキスト1行の幅と高さを返す。
pub fn layout(
    scene: &Scene,
    screens: &[ScreenGeom],
    index: usize,
    measure: &dyn Fn(&str) -> (f64, f64),
) -> Vec<DrawOp> {
    let Some(screen) = screens.get(index) else {
        return Vec::new();
    };
    let mut ops = Vec::new();

    for ink in scene.ink() {
        if let Some(op) = ink_op(ink, screen) {
            ops.push(op);
        }
    }

    // マーカーとテキストの積み重ねを載せる画面。
    let marker = scene.marker();
    let marker_screen = marker.and_then(|m| screen_index_for(screens, m.at));
    if let Some(m) = marker
        && touches(screen, m.at, m.at, MARKER_RADIUS + 2.0)
    {
        ops.push(DrawOp::Marker {
            center: screen.to_local(m.at),
        });
    }

    let mut pills: Vec<(String, PillKind)> = Vec::new();
    if let Some(m) = marker
        && !m.label.is_empty()
    {
        pills.push((m.label.clone(), PillKind::Label));
    }
    if let Some(s) = scene.state_line() {
        pills.push((s.text.clone(), PillKind::State(s.state)));
    }
    if let Some(s) = scene.said() {
        pills.push((s.text.clone(), PillKind::Say));
    }
    if pills.is_empty() {
        return ops;
    }

    // 積み重ねは、見えているマーカーの隣に置く。なければメイン画面に置く。
    let anchor = match (marker, marker_screen) {
        (Some(m), Some(i)) if i == index => Some(Anchor::Marker(screen.to_local(m.at))),
        (Some(_), Some(_)) => None,
        _ if index == 0 => Some(Anchor::TopCenter),
        _ => None,
    };
    let Some(anchor) = anchor else {
        return ops;
    };

    let sized: Vec<(String, PillKind, f64, f64)> = pills
        .into_iter()
        .map(|(text, kind)| {
            let (tw, th) = measure(&text);
            let tw = if tw.is_finite() { tw.max(0.0) } else { 0.0 };
            let th = if th.is_finite() && th > 0.0 {
                th
            } else {
                FONT_SIZE * 1.25
            };
            let max_w = (screen.width - 2.0 * EDGE_MARGIN - 2.0 * PILL_PAD_X).max(0.0);
            (text, kind, tw.min(max_w), th)
        })
        .collect();
    let total_h: f64 = sized
        .iter()
        .map(|(_, _, _, th)| th + 2.0 * PILL_PAD_Y)
        .sum::<f64>()
        + PILL_GAP * (sized.len().saturating_sub(1)) as f64;

    let mut y = match anchor {
        Anchor::Marker(c) => {
            let below = c.y + MARKER_OFFSET;
            if below + total_h <= screen.height - EDGE_MARGIN {
                below
            } else {
                c.y - MARKER_OFFSET - total_h
            }
        }
        Anchor::TopCenter => TOP_INSET,
    };
    y = y.clamp(
        EDGE_MARGIN,
        (screen.height - EDGE_MARGIN - total_h).max(EDGE_MARGIN),
    );

    for (text, kind, tw, th) in sized {
        let w = tw + 2.0 * PILL_PAD_X;
        let h = th + 2.0 * PILL_PAD_Y;
        let x = match anchor {
            Anchor::Marker(c) => {
                let right = c.x + MARKER_OFFSET;
                if right + w <= screen.width - EDGE_MARGIN {
                    right
                } else {
                    c.x - MARKER_OFFSET - w
                }
            }
            Anchor::TopCenter => (screen.width - w) / 2.0,
        };
        let x = x.clamp(
            EDGE_MARGIN,
            (screen.width - EDGE_MARGIN - w).max(EDGE_MARGIN),
        );
        ops.push(DrawOp::Pill {
            origin: LocalPoint::new(x, y),
            width: w,
            height: h,
            text,
            text_origin: LocalPoint::new(x + PILL_PAD_X, y + PILL_PAD_Y),
            kind,
        });
        y += h + PILL_GAP;
    }
    ops
}

#[derive(Clone, Copy)]
enum Anchor {
    Marker(LocalPoint),
    TopCenter,
}

/// `a` と `b` が張る矩形を `pad` だけ広げたものが、画面(少し余白を含む)と
/// 重なるときに true。
fn touches(screen: &ScreenGeom, a: GlobalPoint, b: GlobalPoint, pad: f64) -> bool {
    let min_x = a.x.min(b.x) - pad - CULL_MARGIN;
    let max_x = a.x.max(b.x) + pad + CULL_MARGIN;
    let min_y = a.y.min(b.y) - pad - CULL_MARGIN;
    let max_y = a.y.max(b.y) + pad + CULL_MARGIN;
    max_x >= screen.origin.x
        && min_x <= screen.origin.x + screen.width
        && max_y >= screen.origin.y
        && min_y <= screen.origin.y + screen.height
}

fn ink_op(ink: &Ink, screen: &ScreenGeom) -> Option<DrawOp> {
    match *ink {
        Ink::Circle { center, radius } => {
            touches(screen, center, center, radius).then(|| DrawOp::Circle {
                center: screen.to_local(center),
                radius,
            })
        }
        Ink::Highlight {
            origin,
            width,
            height,
        } => {
            let far = GlobalPoint::new(origin.x + width, origin.y + height);
            touches(screen, origin, far, 0.0).then(|| DrawOp::Highlight {
                origin: screen.to_local(origin),
                width,
                height,
            })
        }
        Ink::Arrow { from, to } => {
            if !touches(screen, from, to, ARROW_HEAD) {
                return None;
            }
            let a = screen.to_local(from);
            let b = screen.to_local(to);
            let (dx, dy) = (b.x - a.x, b.y - a.y);
            if dx.hypot(dy) < 1.0 {
                return None;
            }
            let angle = dy.atan2(dx);
            let spread = std::f64::consts::PI / 7.0;
            let back =
                |ang: f64, len: f64| LocalPoint::new(b.x - ang.cos() * len, b.y - ang.sin() * len);
            Some(DrawOp::Arrow {
                from: a,
                shaft_end: back(angle, ARROW_HEAD * 0.6),
                head: [
                    b,
                    back(angle - spread, ARROW_HEAD),
                    back(angle + spread, ARROW_HEAD),
                ],
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Message;
    use crate::screens::{AppKitRect, screens_from_appkit};

    fn screens() -> Vec<ScreenGeom> {
        screens_from_appkit(&[
            AppKitRect::new(0.0, 0.0, 1440.0, 900.0),
            AppKitRect::new(-1920.0, -180.0, 1920.0, 1080.0),
        ])
    }

    fn measure(text: &str) -> (f64, f64) {
        (text.chars().count() as f64 * 7.0, 15.0)
    }

    fn p(x: f64, y: f64) -> GlobalPoint {
        GlobalPoint::new(x, y)
    }

    fn pills(ops: &[DrawOp]) -> Vec<(LocalPoint, f64, f64, &str, PillKind)> {
        ops.iter()
            .filter_map(|op| match op {
                DrawOp::Pill {
                    origin,
                    width,
                    height,
                    text,
                    kind,
                    ..
                } => Some((*origin, *width, *height, text.as_str(), *kind)),
                _ => None,
            })
            .collect()
    }

    fn assert_inside(screen: &ScreenGeom, ops: &[DrawOp]) {
        for (o, w, h, text, _) in pills(ops) {
            assert!(o.x >= EDGE_MARGIN - 1e-9, "{text}: x {}", o.x);
            assert!(o.y >= EDGE_MARGIN - 1e-9, "{text}: y {}", o.y);
            assert!(
                o.x + w <= screen.width - EDGE_MARGIN + 1e-9,
                "{text}: right"
            );
            assert!(
                o.y + h <= screen.height - EDGE_MARGIN + 1e-9,
                "{text}: bottom"
            );
        }
    }

    #[test]
    fn empty_scene_draws_nothing() {
        let s = Scene::new();
        assert!(layout(&s, &screens(), 0, &measure).is_empty());
        assert!(layout(&s, &screens(), 7, &measure).is_empty());
    }

    #[test]
    fn marker_and_pills_follow_the_marker_screen() {
        let mut s = Scene::new();
        s.apply(
            Message::Target {
                at: p(-1000.0, 500.0),
                label: "Search".into(),
            },
            0.0,
        );
        s.apply(
            Message::State {
                state: AgentState::Working,
                detail: "click".into(),
            },
            0.0,
        );
        let scr = screens();
        let main = layout(&s, &scr, 0, &measure);
        assert!(main.is_empty(), "nothing on the main screen: {main:?}");

        let left = layout(&s, &scr, 1, &measure);
        assert_eq!(
            left.first(),
            Some(&DrawOp::Marker {
                center: LocalPoint::new(920.0, 500.0)
            })
        );
        let ps = pills(&left);
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].0, LocalPoint::new(936.0, 516.0));
        assert_eq!(ps[0].4, PillKind::Label);
        assert_eq!(ps[1].4, PillKind::State(AgentState::Working));
        assert!(ps[1].0.y > ps[0].0.y + ps[0].2);
    }

    #[test]
    fn pills_flip_near_the_bottom_right_corner_and_stay_on_screen() {
        let mut s = Scene::new();
        s.apply(
            Message::Target {
                at: p(1435.0, 895.0),
                label: "a long label near the corner".into(),
            },
            0.0,
        );
        s.apply(Message::Say("Done with that".into()), 0.0);
        let scr = screens();
        let ops = layout(&s, &scr, 0, &measure);
        let ps = pills(&ops);
        assert_eq!(ps.len(), 2);
        // マーカーの左上。
        assert!(ps[0].0.x + ps[0].1 <= 1435.0);
        assert!(ps[1].0.y + ps[1].2 <= 895.0);
        assert_inside(&scr[0], &ops);
    }

    #[test]
    fn without_a_marker_the_state_sits_top_centre_of_the_main_screen() {
        let mut s = Scene::new();
        s.apply(
            Message::State {
                state: AgentState::Thinking,
                detail: String::new(),
            },
            0.0,
        );
        let scr = screens();
        let ops = layout(&s, &scr, 0, &measure);
        let ps = pills(&ops);
        assert_eq!(ps.len(), 1);
        let (o, w, _, text, _) = ps[0];
        assert_eq!(text, "Thinking");
        assert!((o.x + w / 2.0 - 720.0).abs() < 1e-9);
        assert_eq!(o.y, TOP_INSET);
        assert!(layout(&s, &scr, 1, &measure).is_empty());
    }

    #[test]
    fn marker_off_every_screen_puts_text_on_the_main_screen() {
        let mut s = Scene::new();
        s.apply(
            Message::Target {
                at: p(5000.0, 5000.0),
                label: "far".into(),
            },
            0.0,
        );
        let ops = layout(&s, &screens(), 0, &measure);
        assert_eq!(pills(&ops).len(), 1);
        assert!(!ops.iter().any(|o| matches!(o, DrawOp::Marker { .. })));
    }

    #[test]
    fn huge_text_is_limited_to_the_screen_width() {
        let mut s = Scene::new();
        s.apply(Message::Say("x".repeat(160)), 0.0);
        let wide = |t: &str| (t.chars().count() as f64 * 100.0, 15.0);
        let scr = screens();
        let ops = layout(&s, &scr, 0, &wide);
        assert_inside(&scr[0], &ops);
        let bad = |_: &str| (f64::NAN, f64::INFINITY);
        let ops = layout(&s, &scr, 0, &bad);
        assert_eq!(pills(&ops).len(), 1);
        assert_inside(&scr[0], &ops);
    }

    #[test]
    fn ink_is_translated_and_culled_per_screen() {
        let mut s = Scene::new();
        s.apply(
            Message::Ink(Ink::Circle {
                center: p(100.0, 100.0),
                radius: 20.0,
            }),
            0.0,
        );
        s.apply(
            Message::Ink(Ink::Highlight {
                origin: p(-500.0, 200.0),
                width: 100.0,
                height: 50.0,
            }),
            0.0,
        );
        // 左のディスプレイからメインへまたがる。
        s.apply(
            Message::Ink(Ink::Arrow {
                from: p(-200.0, 300.0),
                to: p(200.0, 300.0),
            }),
            0.0,
        );
        let scr = screens();
        let main = layout(&s, &scr, 0, &measure);
        assert_eq!(main.len(), 2);
        assert_eq!(
            main[0],
            DrawOp::Circle {
                center: LocalPoint::new(100.0, 100.0),
                radius: 20.0
            }
        );
        let left = layout(&s, &scr, 1, &measure);
        assert_eq!(left.len(), 2);
        assert_eq!(
            left[0],
            DrawOp::Highlight {
                origin: LocalPoint::new(1420.0, 200.0),
                width: 100.0,
                height: 50.0
            }
        );
        let DrawOp::Arrow {
            from,
            shaft_end,
            head,
        } = &left[1]
        else {
            panic!("expected an arrow, got {:?}", left[1]);
        };
        assert_eq!(*from, LocalPoint::new(1720.0, 300.0));
        assert_eq!(head[0], LocalPoint::new(2120.0, 300.0));
        assert!((shaft_end.x - (2120.0 - ARROW_HEAD * 0.6)).abs() < 1e-9);
        assert!(head[1].x < 2120.0 && head[2].x < 2120.0);
        assert!((head[1].y - 300.0) * (head[2].y - 300.0) < 0.0);
    }

    #[test]
    fn zero_length_arrow_is_skipped() {
        let mut s = Scene::new();
        s.apply(
            Message::Ink(Ink::Arrow {
                from: p(10.0, 10.0),
                to: p(10.0, 10.0),
            }),
            0.0,
        );
        assert!(layout(&s, &screens(), 0, &measure).is_empty());
    }
}
