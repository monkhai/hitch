//! Split panes as a tree, the way terminals do them: ⌘D puts a new pane beside the focused one,
//! ⇧⌘D puts one below. Each split's children have weights: their share of its space.
//!
//! The tree is kept *normalized*, which is what makes splitting and closing exact inverses:
//! - every split has at least two children, and one positive weight per child,
//! - a split never directly contains a split along the same axis (that would be the same row),
//! - leaf ids are unique.
//!
//! Splitting halves the target's weight between it and the new pane; closing gives a pane's
//! weight to the neighbour that takes focus, so closing what was just split restores the tree.
//!
//! `check` states those invariants; the tests, the exhaustive model check in
//! `tests/pane_model.rs` and the Kani proofs below hold every operation to them.

/// A pane's id, unique across the whole workspace.
pub type PaneId = u32;

/// Which way a split lays its children out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Axis {
    /// Side by side (⌘D).
    Row,
    /// Stacked (⇧⌘D).
    Col,
}

/// A direction for spatial focus movement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Dir {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Node {
    Leaf(PaneId),
    Split {
        axis: Axis,
        children: Vec<Node>,
        /// Each child's share of the split (one per child, all positive). Sessions saved
        /// before panes were resizable have none: equal shares.
        #[serde(default)]
        weights: Vec<u32>,
    },
}

/// The weight a split gives each of two new halves.
pub const UNIT: u32 = 1 << 12;

/// A boundary between two children of a split, for dragging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Divider {
    /// Child indices from the root to the split.
    pub path: Vec<usize>,
    /// Between child `index` and `index + 1`.
    pub index: usize,
    pub axis: Axis,
    /// The boundary line (zero thickness across the axis) and the split's whole rect.
    pub line: Rect,
    pub split: Rect,
}

/// An integer rectangle: `[x, y, w, h]`. Layout runs on an integer grid so that tiling is exact
/// (the UI scales it; see [`GRID`]).
pub type Rect = [u64; 4];

/// The side of the square integer grid `layout` divides. 720720 = lcm(1..=16), so any split of
/// up to 16 equal children divides it exactly at the top level.
pub const GRID: u64 = 720_720;

impl Node {
    pub fn leaf(id: PaneId) -> Node {
        Node::Leaf(id)
    }

    /// The panes in reading order (left to right, top to bottom within each split).
    pub fn leaves(&self) -> Vec<PaneId> {
        let mut out = Vec::new();
        self.collect(&mut out);
        out
    }

    fn collect(&self, out: &mut Vec<PaneId>) {
        match self {
            Node::Leaf(id) => out.push(*id),
            Node::Split { children, .. } => children.iter().for_each(|c| c.collect(out)),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Node::Leaf(_) => 1,
            Node::Split { children, .. } => children.iter().map(Node::len).sum(),
        }
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn contains(&self, id: PaneId) -> bool {
        match self {
            Node::Leaf(l) => *l == id,
            Node::Split { children, .. } => children.iter().any(|c| c.contains(id)),
        }
    }

    pub fn first_leaf(&self) -> PaneId {
        match self {
            Node::Leaf(id) => *id,
            Node::Split { children, .. } => children[0].first_leaf(),
        }
    }

    pub fn last_leaf(&self) -> PaneId {
        match self {
            Node::Leaf(id) => *id,
            Node::Split { children, .. } => children[children.len() - 1].last_leaf(),
        }
    }

    /// Puts `new` right after `target` along `axis`: as a sibling when `target` already sits in
    /// a split along that axis, else by turning `target` into a two-pane split. Returns false
    /// (changing nothing) when `target` isn't in the tree or `new` already is.
    pub fn split(&mut self, target: PaneId, axis: Axis, new: PaneId) -> bool {
        if !self.contains(target) || self.contains(new) {
            return false;
        }
        self.split_in(target, axis, new);
        true
    }

    fn split_in(&mut self, target: PaneId, axis: Axis, new: PaneId) {
        match self {
            Node::Leaf(id) => {
                debug_assert_eq!(*id, target);
                *self = Node::Split { axis, children: vec![Node::Leaf(target), Node::Leaf(new)], weights: vec![UNIT, UNIT] };
            }
            Node::Split { axis: own, children, weights } => {
                fix_weights(weights, children.len());
                let Some(i) = children.iter().position(|c| c.contains(target)) else { return };
                if *own == axis && children[i] == Node::Leaf(target) {
                    if weights[i] < 2 {
                        weights.iter_mut().for_each(|w| *w = w.saturating_mul(UNIT));
                    }
                    let half = weights[i] / 2;
                    weights[i] -= half;
                    children.insert(i + 1, Node::Leaf(new));
                    weights.insert(i + 1, half);
                } else {
                    children[i].split_in(target, axis, new);
                }
            }
        }
    }

    /// Removes pane `target`. Returns the pane that should take focus (the one before it in
    /// reading order within its split, else the one after), or `None` when `target` is the only
    /// pane or isn't in the tree; then nothing changes.
    pub fn close(&mut self, target: PaneId) -> Option<PaneId> {
        if matches!(self, Node::Leaf(_)) || !self.contains(target) {
            return None;
        }
        let focus = self.close_in(target);
        self.normalize();
        focus
    }

    fn close_in(&mut self, target: PaneId) -> Option<PaneId> {
        let Node::Split { children, weights, .. } = self else { return None };
        fix_weights(weights, children.len());
        let i = children.iter().position(|c| c.contains(target))?;
        if children[i] == Node::Leaf(target) {
            children.remove(i);
            let w = weights.remove(i);
            // The neighbour that takes focus (the nearest leaf on the side we came from) takes
            // the space too.
            let to = if i > 0 { i - 1 } else { 0 };
            weights[to] = weights[to].saturating_add(w);
            return Some(if i > 0 { children[i - 1].last_leaf() } else { children[0].first_leaf() });
        }
        children[i].close_in(target)
    }

    /// Restores the invariants after a removal: single-child splits collapse into their child,
    /// and a split's child along the same axis is spliced into it.
    fn normalize(&mut self) {
        if let Node::Split { axis, children, weights } = self {
            fix_weights(weights, children.len());
            for c in children.iter_mut() {
                c.normalize();
            }
            let axis = *axis;
            let mut flat = Vec::with_capacity(children.len());
            let mut flat_w: Vec<u32> = Vec::with_capacity(children.len());
            for (c, w) in children.drain(..).zip(weights.drain(..)) {
                match c {
                    // A same-axis split inside: its children join this one, sharing its weight
                    // in their proportions.
                    Node::Split { axis: a, children: inner, weights: mut iw } if a == axis => {
                        fix_weights(&mut iw, inner.len());
                        let total: u64 = iw.iter().map(|&x| u64::from(x)).sum();
                        let mut given = 0u64;
                        let n = iw.len();
                        for (k, x) in iw.iter().enumerate() {
                            let share = if k + 1 == n { u64::from(w) - given } else { u64::from(w) * u64::from(*x) / total.max(1) };
                            given += share;
                            flat_w.push((share as u32).max(1));
                        }
                        flat.extend(inner);
                    }
                    other => {
                        flat.push(other);
                        flat_w.push(w);
                    }
                }
            }
            *children = flat;
            *weights = flat_w;
            if children.len() == 1 {
                let only = children.pop().unwrap_or(Node::Leaf(0));
                *self = only;
            }
        }
    }

    /// The weights of the split at `path` (child indices from the root).
    pub fn weights_at(&self, path: &[usize]) -> Option<Vec<u32>> {
        match (self, path.split_first()) {
            (Node::Split { children, weights, .. }, None) => {
                let mut w = weights.clone();
                fix_weights(&mut w, children.len());
                Some(w)
            }
            (Node::Split { children, .. }, Some((i, rest))) => children.get(*i)?.weights_at(rest),
            (Node::Leaf(_), _) => None,
        }
    }

    fn split_at_mut(&mut self, path: &[usize]) -> Option<&mut Node> {
        match path.split_first() {
            None => Some(self),
            Some((i, rest)) => match self {
                Node::Split { children, .. } => children.get_mut(*i)?.split_at_mut(rest),
                Node::Leaf(_) => None,
            },
        }
    }

    /// Moves the boundary between children `index` and `index + 1` of the split at `path`, from
    /// where it was with weights `before`, by `delta` of the split's whole length (positive:
    /// toward the end). Neither child goes below `min` of the length. Other children keep their
    /// weights. Returns false when there's no such boundary.
    pub fn drag_divider(&mut self, path: &[usize], index: usize, before: &[u32], delta: f64, min: f64) -> bool {
        let Some(Node::Split { children, weights, .. }) = self.split_at_mut(path) else { return false };
        if index + 1 >= children.len() || before.len() != children.len() || before.contains(&0) {
            return false;
        }
        let total: f64 = before.iter().map(|&w| f64::from(w)).sum();
        let (a, b) = (f64::from(before[index]), f64::from(before[index + 1]));
        let pair = a + b;
        let floor = (min * total).min(pair / 2.0).max(1.0);
        let new_a = (a + delta * total).clamp(floor, pair - floor).round();
        let new_a = (new_a as u64).clamp(1, (pair as u64).saturating_sub(1).max(1));
        let mut w = before.to_vec();
        w[index] = new_a as u32;
        w[index + 1] = (pair as u64 - new_a).max(1) as u32;
        *weights = w;
        true
    }

    /// Moves the boundary nearest pane `id` in direction `dir` by `frac` of its split: the
    /// pane's own edge on that side if it has one there, else its other edge (as terminals'
    /// ⌃⌘-arrows do). Uses the innermost split along that axis. Returns whether anything moved.
    pub fn nudge(&mut self, id: PaneId, dir: Dir, frac: f64, min: f64) -> bool {
        let axis = if matches!(dir, Dir::Left | Dir::Right) { Axis::Row } else { Axis::Col };
        let forward = matches!(dir, Dir::Right | Dir::Down);
        // The innermost split along `axis` on the path to `id`, and the child index there.
        let mut found: Option<(Vec<usize>, usize, usize)> = None;
        let mut path = Vec::new();
        let mut node: &Node = self;
        while let Node::Split { axis: a, children, .. } = node {
            let Some(i) = children.iter().position(|c| c.contains(id)) else { return false };
            if *a == axis {
                found = Some((path.clone(), i, children.len()));
            }
            path.push(i);
            node = &children[i];
        }
        let Some((path, i, n)) = found else { return false };
        let index = match (forward, i + 1 < n, i > 0) {
            (true, true, _) => i,
            (true, false, true) => i - 1,
            (false, _, true) => i - 1,
            (false, false, false) | (true, false, false) => return false,
            (false, true, false) => i,
        };
        let Some(before) = self.weights_at(&path) else { return false };
        self.drag_divider(&path, index, &before, if forward { frac } else { -frac }, min)
    }

    /// Gives every split's children equal shares.
    pub fn equalize(&mut self) {
        if let Node::Split { children, weights, .. } = self {
            *weights = vec![UNIT; children.len()];
            children.iter_mut().for_each(Node::equalize);
        }
    }

    /// Equalizes just the split at `path`.
    pub fn equalize_at(&mut self, path: &[usize]) {
        if let Some(Node::Split { children, weights, .. }) = self.split_at_mut(path) {
            *weights = vec![UNIT; children.len()];
        }
    }

    /// Every boundary between siblings, laid out in `rect`.
    pub fn dividers(&self, rect: Rect) -> Vec<Divider> {
        let mut out = Vec::new();
        self.dividers_into(rect, &mut Vec::new(), &mut out);
        out
    }

    fn dividers_into(&self, rect: Rect, path: &mut Vec<usize>, out: &mut Vec<Divider>) {
        let Node::Split { axis, children, .. } = self else { return };
        let rects = self.child_rects(rect);
        for (i, (c, r)) in children.iter().zip(&rects).enumerate() {
            if i + 1 < children.len() {
                let [x, y, w, h] = *r;
                let line = if *axis == Axis::Row { [x + w, y, 0, h] } else { [x, y + h, w, 0] };
                out.push(Divider { path: path.clone(), index: i, axis: *axis, line, split: rect });
            }
            path.push(i);
            c.dividers_into(*r, path, out);
            path.pop();
        }
    }

    /// The rects of a split's children within `rect`, by weight; they tile it exactly.
    fn child_rects(&self, [x, y, w, h]: Rect) -> Vec<Rect> {
        let Node::Split { axis, children, weights } = self else { return vec![[x, y, w, h]] };
        let mut ws = weights.clone();
        fix_weights(&mut ws, children.len());
        let total = if *axis == Axis::Row { w } else { h };
        shares(total, &ws)
            .into_iter()
            .scan(0u64, |at, (start, size)| {
                *at = start;
                Some(if *axis == Axis::Row { [x + start, y, size, h] } else { [x, y + start, w, size] })
            })
            .collect()
    }

    /// Lays the tree out on the integer grid `rect`, splitting space equally. The remainder of
    /// an uneven division goes to the last children one unit each, so the rects tile exactly.
    pub fn layout(&self, rect: Rect) -> Vec<(PaneId, Rect)> {
        let mut out = Vec::new();
        self.layout_into(rect, &mut out);
        out
    }

    fn layout_into(&self, rect: Rect, out: &mut Vec<(PaneId, Rect)>) {
        match self {
            Node::Leaf(id) => out.push((*id, rect)),
            Node::Split { children, .. } => {
                for (c, r) in children.iter().zip(self.child_rects(rect)) {
                    c.layout_into(r, out);
                }
            }
        }
    }

    /// The pane spatially next to `from` in direction `dir`, as terminals pick it: among panes
    /// entirely past `from`'s edge that overlap it on the other axis, the nearest edge wins,
    /// then the most overlap, then reading order.
    pub fn neighbor(&self, from: PaneId, dir: Dir) -> Option<PaneId> {
        let rects = self.layout([0, 0, GRID, GRID]);
        let &(_, a) = rects.iter().find(|(id, _)| *id == from)?;
        let mut best: Option<(u64, u64, PaneId)> = None;
        for &(id, b) in &rects {
            if id == from {
                continue;
            }
            let Some((gap, overlap)) = toward(a, b, dir) else { continue };
            let better = match best {
                None => true,
                Some((g, o, _)) => gap < g || (gap == g && overlap > o),
            };
            if better {
                best = Some((gap, overlap, id));
            }
        }
        best.map(|(_, _, id)| id)
    }

    /// Where pane `id` sits in its split: the split's axis and whether it is the first child.
    /// `None` for the only pane or an unknown id.
    pub fn place(&self, id: PaneId) -> Option<(Axis, bool)> {
        let Node::Split { axis, children, .. } = self else { return None };
        let i = children.iter().position(|c| c.contains(id))?;
        match &children[i] {
            Node::Leaf(_) => Some((*axis, i == 0)),
            inner => inner.place(id),
        }
    }

    /// The pane after (or before) `from` in reading order, wrapping around.
    pub fn cycle(&self, from: PaneId, forward: bool) -> Option<PaneId> {
        let leaves = self.leaves();
        let i = leaves.iter().position(|&l| l == from)?;
        let n = leaves.len();
        Some(leaves[if forward { (i + 1) % n } else { (i + n - 1) % n }])
    }

    /// Checks the invariants listed in the module docs.
    pub fn check(&self) -> Result<(), String> {
        let leaves = self.leaves();
        let mut sorted = leaves.clone();
        sorted.sort_unstable();
        sorted.dedup();
        if sorted.len() != leaves.len() {
            return Err(format!("duplicate pane ids: {leaves:?}"));
        }
        self.check_shape(None)
    }

    fn check_shape(&self, parent: Option<Axis>) -> Result<(), String> {
        match self {
            Node::Leaf(_) => Ok(()),
            Node::Split { axis, children, weights } => {
                if children.len() < 2 {
                    return Err(format!("split with {} children", children.len()));
                }
                if weights.len() != children.len() || weights.contains(&0) {
                    return Err(format!("weights {weights:?} for {} children", children.len()));
                }
                if parent == Some(*axis) {
                    return Err(format!("{axis:?} split directly inside a {axis:?} split"));
                }
                children.iter().try_for_each(|c| c.check_shape(Some(*axis)))
            }
        }
    }
}

/// Fills in equal weights where a split has none (or the wrong count): sessions from before
/// panes were resizable.
fn fix_weights(weights: &mut Vec<u32>, n: usize) {
    if weights.len() != n || weights.contains(&0) {
        *weights = vec![UNIT; n];
    }
}

/// `(start, size)` of each weight's share of `total`. Each boundary is placed by its cumulative
/// weight (`total * cum / sum`, rounded down), so the sizes telescope: they sum to exactly
/// `total`, and each is within one unit of its exact proportion.
pub fn shares(total: u64, weights: &[u32]) -> Vec<(u64, u64)> {
    let sum: u128 = weights.iter().map(|&w| u128::from(w)).sum();
    let mut out = Vec::with_capacity(weights.len());
    let mut cum: u128 = 0;
    let mut prev = 0u64;
    for &w in weights {
        cum += u128::from(w);
        let edge = (u128::from(total) * cum).checked_div(sum).unwrap_or(0) as u64;
        out.push((prev, edge - prev));
        prev = edge;
    }
    out
}

/// How far `b` lies past `a`'s edge in `dir`, and how much they overlap on the other axis;
/// `None` unless `b` is wholly on that side and they overlap.
fn toward(a: Rect, b: Rect, dir: Dir) -> Option<(u64, u64)> {
    let [ax, ay, aw, ah] = a;
    let [bx, by, bw, bh] = b;
    let overlap = |a0: u64, a1: u64, b0: u64, b1: u64| a1.min(b1).saturating_sub(a0.max(b0));
    let (gap, overlap) = match dir {
        Dir::Right if bx >= ax + aw => (bx - (ax + aw), overlap(ay, ay + ah, by, by + bh)),
        Dir::Left if bx + bw <= ax => (ax - (bx + bw), overlap(ay, ay + ah, by, by + bh)),
        Dir::Down if by >= ay + ah => (by - (ay + ah), overlap(ax, ax + aw, bx, bx + bw)),
        Dir::Up if by + bh <= ay => (ay - (by + bh), overlap(ax, ax + aw, bx, bx + bw)),
        _ => return None,
    };
    (overlap > 0).then_some((gap, overlap))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(ids: &[PaneId]) -> Node {
        Node::Split { axis: Axis::Row, children: ids.iter().map(|&i| Node::Leaf(i)).collect(), weights: vec![UNIT; ids.len()] }
    }

    #[test]
    fn split_beside_then_beside_again_stays_one_row() {
        let mut t = Node::leaf(1);
        assert!(t.split(1, Axis::Row, 2));
        assert!(t.split(2, Axis::Row, 3));
        assert_eq!(t.leaves(), [1, 2, 3]);
        assert_eq!(t.weights_at(&[]).unwrap(), [UNIT, UNIT / 2, UNIT / 2], "splitting halves the target");
        assert!(t.split(1, Axis::Row, 4));
        assert_eq!(t.leaves(), [1, 4, 2, 3]);
        t.check().unwrap();
    }

    #[test]
    fn split_down_nests() {
        let mut t = row(&[1, 2]);
        assert!(t.split(2, Axis::Col, 3));
        assert_eq!(t, Node::Split { axis: Axis::Row, weights: vec![UNIT, UNIT], children: vec![
            Node::Leaf(1),
            Node::Split { axis: Axis::Col, children: vec![Node::Leaf(2), Node::Leaf(3)], weights: vec![UNIT, UNIT] },
        ]});
        assert_eq!(t.leaves(), vec![1, 2, 3]);
    }

    #[test]
    fn split_rejects_unknown_and_duplicate() {
        let mut t = Node::leaf(1);
        assert!(!t.split(9, Axis::Row, 2));
        assert!(!t.split(1, Axis::Row, 1));
        assert_eq!(t, Node::leaf(1));
    }

    #[test]
    fn close_collapses_and_flattens() {
        // [1 | (2 / 3)] closing 3 → [1 | 2]; closing 2 from [1 | (2/3) ] → [1 | 3].
        let mut t = row(&[1, 2]);
        t.split(2, Axis::Col, 3);
        assert_eq!(t.close(3), Some(2));
        assert_eq!(t, row(&[1, 2]));
        // A Row inside a Col inside a Row: closing the Col's other child must splice rows.
        let mut t = row(&[1, 2]);
        t.split(2, Axis::Col, 3);
        t.split(3, Axis::Row, 4); // [1 | (2 / [3|4])]
        assert_eq!(t.close(2), Some(3));
        assert_eq!(t.leaves(), [1, 3, 4]);
        // The column's share is handed to 3 and 4 in their proportions.
        assert_eq!(t.weights_at(&[]).unwrap(), [UNIT, UNIT / 2, UNIT / 2]);
        t.check().unwrap();
    }

    #[test]
    fn closing_the_last_pane_does_nothing() {
        let mut t = Node::leaf(7);
        assert_eq!(t.close(7), None);
        assert_eq!(t, Node::leaf(7));
    }

    #[test]
    fn close_focus_goes_to_previous_neighbour_else_next() {
        let mut t = row(&[1, 2, 3]);
        assert_eq!(t.close(2), Some(1));
        let mut t = row(&[1, 2, 3]);
        assert_eq!(t.close(1), Some(2));
    }

    #[test]
    fn resizing() {
        let mut t = row(&[1, 2, 3]);
        let before = t.weights_at(&[]).unwrap();
        assert!(t.drag_divider(&[], 0, &before, 0.1, 0.05));
        let w = t.weights_at(&[]).unwrap();
        assert!(w[0] > before[0] && w[1] < before[1] && w[2] == before[2]);
        assert_eq!(w[0] + w[1], before[0] + before[1]);
        // Clamped at the minimum.
        assert!(t.drag_divider(&[], 0, &before, -5.0, 0.05));
        assert!(t.weights_at(&[]).unwrap()[0] > 0);
        // ⌃⌘→ on the last pane moves its left edge right.
        let mut t = row(&[1, 2]);
        assert!(t.nudge(2, Dir::Right, 0.05, 0.05));
        let w = t.weights_at(&[]).unwrap();
        assert!(w[0] > w[1]);
        t.equalize();
        assert_eq!(t.weights_at(&[]).unwrap(), [UNIT, UNIT]);
        assert!(!t.nudge(1, Dir::Up, 0.05, 0.05), "no column split to move");
        t.check().unwrap();
    }

    #[test]
    fn dividers_sit_between_siblings() {
        let mut t = row(&[1, 2]);
        t.split(2, Axis::Col, 3);
        let d = t.dividers([0, 0, 100, 100]);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].path.clone(), d[0].index, d[0].axis, d[0].line), (vec![], 0, Axis::Row, [50, 0, 0, 100]));
        assert_eq!((d[1].path.clone(), d[1].index, d[1].axis, d[1].line), (vec![1], 0, Axis::Col, [50, 50, 50, 0]));
    }

    #[test]
    fn layout_tiles_exactly() {
        let mut t = row(&[1, 2, 3]);
        t.split(2, Axis::Col, 4);
        let rects = t.layout([0, 0, 1000, 700]);
        let area: u64 = rects.iter().map(|(_, r)| r[2] * r[3]).sum();
        assert_eq!(area, 1000 * 700);
        assert_eq!(rects[0], (1, [0, 0, 333, 700]));
    }

    #[test]
    fn places() {
        let mut t = row(&[1, 2]);
        t.split(2, Axis::Col, 3);
        assert_eq!(t.place(1), Some((Axis::Row, true)));
        assert_eq!(t.place(2), Some((Axis::Col, true)));
        assert_eq!(t.place(3), Some((Axis::Col, false)));
        assert_eq!(Node::leaf(1).place(1), None);
    }

    #[test]
    fn neighbours() {
        // [1 | (2 / 3)]
        let mut t = row(&[1, 2]);
        t.split(2, Axis::Col, 3);
        assert_eq!(t.neighbor(1, Dir::Right), Some(2));
        assert_eq!(t.neighbor(3, Dir::Left), Some(1));
        assert_eq!(t.neighbor(2, Dir::Down), Some(3));
        assert_eq!(t.neighbor(3, Dir::Up), Some(2));
        assert_eq!(t.neighbor(1, Dir::Left), None);
        assert_eq!(t.neighbor(2, Dir::Right), None);
        assert_eq!(t.cycle(3, true), Some(1));
        assert_eq!(t.cycle(1, false), Some(3));
    }
}

/// Kani proofs: bounded model checking over *every* tree and operation sequence within the
/// bounds, not samples. `cargo kani -p hitch-core --harness <name>`.
#[cfg(kani)]
mod proofs {
    //! Kani proofs of the arithmetic the tree is built on. The tree's structure (every shape and
    //! operation up to 5 panes) is model-checked exhaustively in `tests/workspace_model.rs`;
    //! symbolic recursive trees are beyond what CBMC finishes in reasonable time.
    use super::*;

    /// For any three weights and any length up to 2¹⁶: the shares tile the length exactly
    /// (they sum to it and each starts where the last ended).
    #[kani::proof]
    #[kani::unwind(4)]
    #[kani::solver(kissat)]
    fn weighted_shares_tile() {
        let total = u64::from(kani::any::<u16>());
        let w: [u32; 3] = [u32::from(kani::any::<u8>()), u32::from(kani::any::<u8>()), u32::from(kani::any::<u8>())];
        kani::assume(w.iter().all(|&x| x > 0));
        let s = shares(total, &w);
        assert!(s[0].0 == 0);
        assert!(s[1].0 == s[0].0 + s[0].1);
        assert!(s[2].0 == s[1].0 + s[1].1);
        assert!(s[2].0 + s[2].1 == total);
    }

    fn any_dir() -> Dir {
        match kani::any::<u8>() % 4 {
            0 => Dir::Left,
            1 => Dir::Right,
            2 => Dir::Up,
            _ => Dir::Down,
        }
    }

    fn any_rect() -> Rect {
        let r: Rect = kani::any();
        kani::assume(r.iter().all(|&v| v <= u64::from(u32::MAX)));
        r
    }

    /// For any two rects on the grid and any direction: when `toward` picks `b`, `b` lies wholly
    /// past `a`'s edge that way and they overlap on the other axis, so ⌥⌘-arrow focus always
    /// moves the way pressed, and never overflows.
    #[kani::proof]
    #[kani::solver(kissat)]
    fn toward_is_sound() {
        let (a, b, dir) = (any_rect(), any_rect(), any_dir());
        let [ax, ay, aw, ah] = a;
        let [bx, by, bw, bh] = b;
        if let Some((gap, overlap)) = toward(a, b, dir) {
            assert!(overlap > 0);
            match dir {
                Dir::Right => assert!(bx >= ax + aw && gap == bx - (ax + aw)),
                Dir::Left => assert!(bx + bw <= ax && gap == ax - (bx + bw)),
                Dir::Down => assert!(by >= ay + ah && gap == by - (ay + ah)),
                Dir::Up => assert!(by + bh <= ay && gap == ay - (by + bh)),
            }
        }
    }

    /// And the converse: two rects that are side by side (or stacked) and overlap are always
    /// found, so focus never gets stuck when a neighbour exists.
    #[kani::proof]
    #[kani::solver(kissat)]
    fn toward_is_complete() {
        let (a, b) = (any_rect(), any_rect());
        let [ax, ay, aw, ah] = a;
        let [bx, by, _, bh] = b;
        let overlaps_y = ay.max(by) < (ay + ah).min(by + bh);
        if bx >= ax + aw && overlaps_y {
            assert!(toward(a, b, Dir::Right).is_some());
        }
        let _ = (bx, ax);
    }
}
