//! Explicit-state model checking of tabs and split panes.
//!
//! Starting from a fresh workspace, a breadth-first search applies *every* operation the app can
//! perform (every tab index, every pane, every direction) to every reachable state, within
//! bounds on tabs and panes, deduplicating states. At each transition it checks:
//!
//! - the workspace invariants (`Workspace::check`),
//! - that the returned `Change` describes exactly how the set of panes changed, so the app's
//!   per-pane map can never drift from the workspace,
//! - per-operation contracts (split adds one focused pane to the right/below; close removes
//!   exactly the focused pane and focuses one that exists; spatial moves go the right way;
//!   cycling visits every pane; split-then-close is the identity on the visible state).
//!
//! The bounds cover every tree shape up to `MAX_PANES` panes, which is where the structural
//! edge cases (nested splits collapsing, same-axis flattening) live.

use hitch_core::pane::{Axis, Dir, GRID, PaneId};
use hitch_core::workspace::{Change, Workspace};
use std::collections::{BTreeSet, HashSet, VecDeque};

const MAX_TABS: usize = 3;
const MAX_PANES: usize = 5;

#[derive(Clone, Copy, Debug)]
enum Op {
    NewTab,
    CloseTab(usize),
    SelectTab(usize),
    CycleTab(bool),
    MoveTab(bool),
    Split(Axis),
    ClosePane,
    ClosePaneId(PaneId),
    FocusDir(Dir),
    CyclePane(bool),
    FocusPane(PaneId),
    ToggleZoom,
}

fn ops(w: &Workspace) -> Vec<Op> {
    let mut v = vec![Op::CycleTab(true), Op::CycleTab(false), Op::MoveTab(true), Op::MoveTab(false), Op::ClosePane, Op::ToggleZoom];
    v.extend([true, false].map(Op::CyclePane));
    v.extend([Dir::Left, Dir::Right, Dir::Up, Dir::Down].map(Op::FocusDir));
    let panes = w.all_panes().len();
    if w.tabs.len() < MAX_TABS && panes < MAX_PANES {
        v.push(Op::NewTab);
    }
    if panes < MAX_PANES {
        v.extend([Axis::Row, Axis::Col].map(Op::Split));
    }
    for i in 0..w.tabs.len() + 1 {
        v.push(Op::CloseTab(i));
        v.push(Op::SelectTab(i));
    }
    for p in w.all_panes() {
        v.push(Op::ClosePaneId(p));
        v.push(Op::FocusPane(p));
    }
    v.push(Op::ClosePaneId(9999)); // a pane that doesn't exist
    v
}

fn apply(w: &mut Workspace, op: Op) -> Change {
    match op {
        Op::NewTab => w.new_tab(),
        Op::CloseTab(i) => w.close_tab(i),
        Op::SelectTab(i) => w.select_tab(i),
        Op::CycleTab(f) => w.cycle_tab(f),
        Op::MoveTab(f) => w.move_tab(f),
        Op::Split(a) => w.split(a),
        Op::ClosePane => w.close_pane(),
        Op::ClosePaneId(p) => w.close_pane_id(p),
        Op::FocusDir(d) => w.focus_dir(d),
        Op::CyclePane(f) => w.cycle_pane(f),
        Op::FocusPane(p) => w.focus_pane(p),
        Op::ToggleZoom => w.toggle_zoom(),
    }
}

fn pane_set(w: &Workspace) -> BTreeSet<PaneId> {
    w.all_panes().into_iter().collect()
}

/// The visible state: everything but the id counter.
fn visible(w: &Workspace) -> (Vec<hitch_core::workspace::Tab>, usize) {
    (w.tabs.clone(), w.active)
}

fn check_transition(before: &Workspace, op: Op, after: &Workspace, change: &Change) {
    let ctx = || format!("\nop {op:?}\nbefore {before:#?}\nafter {after:#?}\nchange {change:?}");
    if let Err(e) = after.check() {
        panic!("invariant broken: {e}{}", ctx());
    }
    let (b, a) = (pane_set(before), pane_set(after));
    // The Change is an exact diff of the pane set.
    match change {
        Change::Nothing | Change::Moved | Change::LastClosed => {
            assert_eq!(a, b, "panes changed without saying so{}", ctx());
        }
        Change::Added(p) => {
            assert!(!b.contains(p) && a.contains(p), "Added {p} wrong{}", ctx());
            let mut expect = b.clone();
            expect.insert(*p);
            assert_eq!(a, expect, "Added changed other panes{}", ctx());
        }
        Change::Removed(ps) => {
            assert!(!ps.is_empty(), "empty removal{}", ctx());
            let mut expect = b.clone();
            for p in ps {
                assert!(expect.remove(p), "removed {p} that wasn't there{}", ctx());
            }
            assert_eq!(a, expect, "Removed changed other panes{}", ctx());
        }
    }
    if matches!(change, Change::Nothing | Change::LastClosed) {
        assert_eq!(before, after, "Nothing/LastClosed but the state changed{}", ctx());
    }
    match op {
        Op::Split(axis) if b.len() < MAX_PANES => {
            let Change::Added(p) = change else { panic!("split didn't add{}", ctx()) };
            assert_eq!(after.focused(), *p, "new pane not focused{}", ctx());
            assert_eq!(after.active, before.active);
            // The new pane sits right after the old focus in reading order and on the right
            // side spatially.
            let leaves = after.tab().root.leaves();
            let i = leaves.iter().position(|&l| l == before.focused()).unwrap();
            assert_eq!(leaves.get(i + 1), Some(p), "new pane not next in reading order{}", ctx());
            let dir = if axis == Axis::Row { Dir::Right } else { Dir::Down };
            let back = if axis == Axis::Row { Dir::Left } else { Dir::Up };
            assert_eq!(after.tab().root.neighbor(before.focused(), dir), Some(*p), "new pane not {dir:?} of its source{}", ctx());
            assert_eq!(after.tab().root.neighbor(*p, back), Some(before.focused()), "source not {back:?} of new pane{}", ctx());
            // Closing it again restores everything visible, with focus back where it was.
            let mut undo = after.clone();
            undo.close_pane();
            let mut expect = before.clone();
            expect.tabs[expect.active].zoomed = false; // splitting unzooms
            assert_eq!(visible(&undo), visible(&expect), "split∘close isn't identity{}", ctx());
        }
        Op::ClosePane => {
            if before.all_panes().len() == 1 {
                assert_eq!(*change, Change::LastClosed, "{}", ctx());
            } else {
                // Exactly the focused pane goes (with its tab, if it was the tab's only pane).
                assert_eq!(*change, Change::Removed(vec![before.focused()]), "{}", ctx());
            }
        }
        Op::FocusDir(dir) if *change == Change::Moved => {
            let rects = after.tab().root.layout([0, 0, GRID, GRID]);
            let r = |id| rects.iter().find(|(p, _)| *p == id).unwrap().1;
            let (from, to) = (r(before.focused()), r(after.focused()));
            let ok = match dir {
                Dir::Right => to[0] >= from[0] + from[2],
                Dir::Left => to[0] + to[2] <= from[0],
                Dir::Down => to[1] >= from[1] + from[3],
                Dir::Up => to[1] + to[3] <= from[1],
            };
            assert!(ok, "moved focus the wrong way{}", ctx());
        }
        _ => {}
    }
}

#[test]
fn exhaustive_workspace_model_check() {
    let start = Workspace::new();
    let mut seen: HashSet<Workspace> = HashSet::new();
    let mut queue = VecDeque::from([start.clone()]);
    seen.insert(start);
    let mut transitions = 0usize;
    let mut tree_shapes = HashSet::new();
    while let Some(w) = queue.pop_front() {
        for op in ops(&w) {
            let mut next = w.clone();
            let change = apply(&mut next, op);
            check_transition(&w, op, &next, &change);
            transitions += 1;
            for t in &next.tabs {
                tree_shapes.insert(format!("{:?}", shape(&t.root)));
            }
            // Bound the search on visible state so the id counter doesn't make it infinite:
            // states equal up to renumbering behave the same.
            if next.all_panes().len() <= MAX_PANES && seen.insert(canonical(&next)) {
                queue.push_back(next);
            }
        }
    }
    eprintln!("model check: {} states, {transitions} transitions, {} distinct tree shapes", seen.len(), tree_shapes.len());
    assert!(seen.len() > 1000, "search too small: {}", seen.len());
    // Every pane-tree shape up to 5 panes is reached. Normalized trees with two alternating axes
    // number twice the little Schröder numbers: 1, 2, 6, 22, 90 for 1..=5 panes, 121 in all.
    assert_eq!(tree_shapes.len(), 121, "shapes reached");
}

/// The tree with ids erased.
fn shape(n: &hitch_core::pane::Node) -> String {
    match n {
        hitch_core::pane::Node::Leaf(_) => "L".into(),
        hitch_core::pane::Node::Split { axis, children, .. } => {
            format!("{}({})", if *axis == Axis::Row { "R" } else { "C" }, children.iter().map(shape).collect::<Vec<_>>().join(","))
        }
    }
}

/// Renumbers panes and tabs in order of appearance, so states that differ only by ids collapse.
fn canonical(w: &Workspace) -> Workspace {
    let mut map = std::collections::HashMap::new();
    let mut next = 1u32;
    let mut tabs = Vec::new();
    for t in &w.tabs {
        let mut tab = t.clone();
        tab.id = { let id = next; next += 1; id };
        tab.root = renumber(&t.root, &mut map, &mut next);
        // Weights don't change which operations apply, and halving them again and again would
        // make the search endless: states that differ only in weights are one state. (Every
        // transition still checks the weights it produces, split∘close exactly.)
        tab.root.equalize();
        tab.focus = map[&t.focus];
        tabs.push(tab);
    }
    Workspace::restore(tabs, w.active)
}

fn renumber(n: &hitch_core::pane::Node, map: &mut std::collections::HashMap<u32, u32>, next: &mut u32) -> hitch_core::pane::Node {
    use hitch_core::pane::Node;
    match n {
        Node::Leaf(id) => Node::Leaf(*map.entry(*id).or_insert_with(|| { let v = *next; *next += 1; v })),
        Node::Split { axis, children, weights } => Node::Split { axis: *axis, children: children.iter().map(|c| renumber(c, map, next)).collect(), weights: weights.clone() },
    }
}

/// Cycling forward from any pane visits every pane of the tab exactly once before returning.
#[test]
fn cycling_visits_every_pane() {
    let mut w = Workspace::new();
    for axis in [Axis::Row, Axis::Col, Axis::Row, Axis::Col] {
        w.split(axis);
    }
    let start = w.focused();
    let mut visited = vec![start];
    loop {
        w.cycle_pane(true);
        if w.focused() == start {
            break;
        }
        visited.push(w.focused());
    }
    let mut leaves = w.tab().root.leaves();
    leaves.sort();
    visited.sort();
    assert_eq!(visited, leaves);
}

/// Long random runs of every operation, resizes included, keep the invariants and tile the
/// panes exactly whatever the weights become.
#[test]
fn random_runs_with_resizing_keep_invariants() {
    use hitch_core::pane::GRID;
    let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut rand = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n.max(1) as u64) as usize
    };
    for _run in 0..300 {
        let mut w = Workspace::new();
        for _ in 0..200 {
            let before = w.clone();
            let op = match rand(6) {
                0 => {
                    let ops = ops(&w);
                    let op = ops[rand(ops.len())];
                    apply(&mut w, op);
                    format!("{op:?}")
                }
                1 if w.all_panes().len() < 8 => {
                    w.split(if rand(2) == 0 { Axis::Row } else { Axis::Col });
                    "split".into()
                }
                2 => {
                    let dir = [Dir::Left, Dir::Right, Dir::Up, Dir::Down][rand(4)];
                    w.nudge(dir, 0.01 + rand(30) as f64 / 100.0);
                    format!("nudge {dir:?}")
                }
                3 => {
                    let tab = w.tab().clone();
                    let divs = tab.root.dividers([0, 0, GRID, GRID]);
                    if let Some(d) = divs.get(rand(divs.len().max(1))) {
                        let before = tab.root.weights_at(&d.path).unwrap();
                        let delta = rand(200) as f64 / 100.0 - 1.0;
                        w.drag_divider(&d.path, d.index, &before, delta);
                    }
                    "drag".into()
                }
                4 => {
                    w.equalize();
                    "equalize".into()
                }
                _ => {
                    w.close_pane();
                    "close".into()
                }
            };
            if let Err(e) = w.check() {
                panic!("after {op}: {e}\nbefore {before:#?}\nafter {w:#?}");
            }
            for t in &w.tabs {
                let rects = t.root.layout([0, 0, GRID, GRID]);
                let area: u128 = rects.iter().map(|(_, r)| u128::from(r[2]) * u128::from(r[3])).sum();
                assert_eq!(area, u128::from(GRID) * u128::from(GRID), "after {op}: panes don't tile");
            }
        }
    }
}
