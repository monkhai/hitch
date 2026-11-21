//! Tabs of split panes, with focus. This holds ids only: the app keeps each pane's request
//! keyed by its [`PaneId`] and creates or drops it as the [`Change`]s returned here say.
//!
//! Invariants (`check`): at least one tab; `active` names a tab; each tab's `focus` is one of
//! its panes; pane ids are unique across all tabs and below `next_id`.

use crate::pane::{Axis, Dir, Node, PaneId};

pub type TabId = u32;

/// The smallest share of its split a pane can be resized to.
pub const MIN_SHARE: f64 = 0.08;

#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Tab {
    pub id: TabId,
    pub root: Node,
    pub focus: PaneId,
    /// The focused pane fills the tab (⇧⌘↩), the others hidden but kept.
    pub zoomed: bool,
    /// The name the user gave the tab; empty: it's named after its focused request.
    #[serde(default)]
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Workspace {
    pub tabs: Vec<Tab>,
    pub active: usize,
    next_id: u32,
}

/// What an operation did to the set of panes, for the app to mirror.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Nothing,
    /// Focus or selection moved; no panes came or went.
    Moved,
    Added(PaneId),
    Removed(Vec<PaneId>),
    /// The last pane of the last tab closed: the app should quit or start fresh. Nothing was
    /// removed; the workspace still has its one pane.
    LastClosed,
}

impl Default for Workspace {
    fn default() -> Self {
        Workspace::new()
    }
}

impl Workspace {
    /// One tab with one pane (id 1).
    pub fn new() -> Workspace {
        Workspace { tabs: vec![Tab { id: 1, root: Node::leaf(1), focus: 1, zoomed: false, name: String::new() }], active: 0, next_id: 2 }
    }

    /// Rebuilds a workspace from saved tabs, fixing anything that breaks the invariants (a
    /// focus not in its tab, duplicate ids, an empty list) rather than failing.
    pub fn restore(tabs: Vec<Tab>, active: usize) -> Workspace {
        let mut seen = std::collections::HashSet::new();
        let mut kept = Vec::new();
        for mut tab in tabs {
            if tab.root.check().is_err() || tab.root.leaves().iter().any(|l| seen.contains(l)) {
                continue;
            }
            seen.extend(tab.root.leaves());
            if !tab.root.contains(tab.focus) {
                tab.focus = tab.root.first_leaf();
            }
            kept.push(tab);
        }
        if kept.is_empty() {
            return Workspace::new();
        }
        let max_pane = seen.iter().copied().max().unwrap_or(0);
        let max_tab = kept.iter().map(|t| t.id).max().unwrap_or(0);
        let next_id = max_pane.max(max_tab) + 1;
        // Tab ids share the counter with panes, so make them unique too.
        let mut tab_ids = std::collections::HashSet::new();
        let mut next = next_id;
        for t in &mut kept {
            if !tab_ids.insert(t.id) {
                t.id = next;
                next += 1;
                tab_ids.insert(t.id);
            }
        }
        let active = active.min(kept.len() - 1);
        Workspace { tabs: kept, active, next_id: next }
    }

    fn fresh(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// The next id `fresh` hands out (for state hashing in tests).
    pub fn next_id(&self) -> u32 {
        self.next_id
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active]
    }

    /// The focused pane of the active tab.
    pub fn focused(&self) -> PaneId {
        self.tab().focus
    }

    /// Every pane in every tab.
    pub fn all_panes(&self) -> Vec<PaneId> {
        self.tabs.iter().flat_map(|t| t.root.leaves()).collect()
    }

    /// Which tab holds `pane`.
    pub fn tab_of(&self, pane: PaneId) -> Option<usize> {
        self.tabs.iter().position(|t| t.root.contains(pane))
    }

    /// Opens a tab after the active one, with one new pane, and selects it.
    pub fn new_tab(&mut self) -> Change {
        let id = self.fresh();
        let pane = self.fresh();
        self.tabs.insert(self.active + 1, Tab { id, root: Node::leaf(pane), focus: pane, zoomed: false, name: String::new() });
        self.active += 1;
        Change::Added(pane)
    }

    /// Closes tab `i` and all its panes. Selects the tab that slides into its place, else the
    /// one before. Closing the only tab is `LastClosed`.
    /// Names tab `i`; a blank name gives it back its automatic one. Whether anything changed.
    pub fn rename_tab(&mut self, i: usize, name: &str) -> bool {
        let Some(tab) = self.tabs.get_mut(i) else { return false };
        let name = name.trim();
        if tab.name == name {
            return false;
        }
        tab.name = name.to_string();
        true
    }

    pub fn close_tab(&mut self, i: usize) -> Change {
        if i >= self.tabs.len() {
            return Change::Nothing;
        }
        if self.tabs.len() == 1 {
            return Change::LastClosed;
        }
        let tab = self.tabs.remove(i);
        if self.active > i || self.active == self.tabs.len() {
            self.active -= 1;
        }
        Change::Removed(tab.root.leaves())
    }

    pub fn select_tab(&mut self, i: usize) -> Change {
        if i < self.tabs.len() && i != self.active {
            self.active = i;
            Change::Moved
        } else {
            Change::Nothing
        }
    }

    /// The next or previous tab, wrapping.
    pub fn cycle_tab(&mut self, forward: bool) -> Change {
        let n = self.tabs.len();
        let i = if forward { (self.active + 1) % n } else { (self.active + n - 1) % n };
        self.select_tab(i)
    }

    /// Moves the active tab one place left or right (no wrap).
    pub fn move_tab(&mut self, forward: bool) -> Change {
        let i = self.active;
        let j = if forward { i + 1 } else { i.wrapping_sub(1) };
        if j >= self.tabs.len() {
            return Change::Nothing;
        }
        self.tabs.swap(i, j);
        self.active = j;
        Change::Moved
    }

    /// Splits the focused pane: `Row` puts the new pane to its right, `Col` below. The new
    /// pane takes focus, and a zoomed tab unzooms so it shows.
    pub fn split(&mut self, axis: Axis) -> Change {
        let pane = self.fresh();
        let tab = self.tab_mut();
        let focus = tab.focus;
        if !tab.root.split(focus, axis, pane) {
            return Change::Nothing;
        }
        tab.focus = pane;
        tab.zoomed = false;
        Change::Added(pane)
    }

    /// Closes the focused pane; its tab closes with its last pane.
    pub fn close_pane(&mut self) -> Change {
        let focus = self.focused();
        self.close_pane_id(focus)
    }

    /// Closes pane `id` wherever it is.
    pub fn close_pane_id(&mut self, id: PaneId) -> Change {
        let Some(ti) = self.tab_of(id) else { return Change::Nothing };
        let tab = &mut self.tabs[ti];
        if tab.root.len() == 1 {
            return self.close_tab(ti);
        }
        let next = tab.root.close(id);
        if tab.focus == id {
            tab.focus = next.unwrap_or_else(|| tab.root.first_leaf());
        }
        if tab.root.len() == 1 {
            tab.zoomed = false;
        }
        Change::Removed(vec![id])
    }

    /// Moves focus to the pane spatially next to the focused one.
    pub fn focus_dir(&mut self, dir: Dir) -> Change {
        let tab = self.tab_mut();
        if tab.zoomed {
            return Change::Nothing;
        }
        match tab.root.neighbor(tab.focus, dir) {
            Some(p) => {
                tab.focus = p;
                Change::Moved
            }
            None => Change::Nothing,
        }
    }

    /// Moves focus to the next or previous pane in reading order, wrapping. In a zoomed tab
    /// the zoom follows focus.
    pub fn cycle_pane(&mut self, forward: bool) -> Change {
        let tab = self.tab_mut();
        match tab.root.cycle(tab.focus, forward) {
            Some(p) if p != tab.focus => {
                tab.focus = p;
                Change::Moved
            }
            _ => Change::Nothing,
        }
    }

    /// Focuses `pane`, selecting its tab.
    pub fn focus_pane(&mut self, pane: PaneId) -> Change {
        let Some(ti) = self.tab_of(pane) else { return Change::Nothing };
        if ti == self.active && self.tabs[ti].focus == pane {
            return Change::Nothing;
        }
        self.active = ti;
        self.tabs[ti].focus = pane;
        Change::Moved
    }

    /// Moves the boundary nearest the focused pane in `dir` by `frac` of its split (⌃⌘-arrows).
    pub fn nudge(&mut self, dir: Dir, frac: f64) -> Change {
        let tab = self.tab_mut();
        if tab.zoomed {
            return Change::Nothing;
        }
        let focus = tab.focus;
        if tab.root.nudge(focus, dir, frac, MIN_SHARE) { Change::Moved } else { Change::Nothing }
    }

    /// Drags a boundary of the active tab (see [`Node::drag_divider`]).
    pub fn drag_divider(&mut self, path: &[usize], index: usize, before: &[u32], delta: f64) -> Change {
        if self.tab_mut().root.drag_divider(path, index, before, delta, MIN_SHARE) { Change::Moved } else { Change::Nothing }
    }

    /// Equalizes one split of the active tab (a double-click on its divider).
    pub fn equalize_at(&mut self, path: &[usize]) -> Change {
        self.tab_mut().root.equalize_at(path);
        Change::Moved
    }

    /// Gives every pane in the active tab an equal share.
    pub fn equalize(&mut self) -> Change {
        self.tab_mut().root.equalize();
        Change::Moved
    }

    pub fn toggle_zoom(&mut self) -> Change {
        let tab = self.tab_mut();
        if tab.root.len() == 1 {
            return Change::Nothing;
        }
        tab.zoomed = !tab.zoomed;
        Change::Moved
    }

    pub fn check(&self) -> Result<(), String> {
        if self.tabs.is_empty() {
            return Err("no tabs".into());
        }
        if self.active >= self.tabs.len() {
            return Err(format!("active {} of {} tabs", self.active, self.tabs.len()));
        }
        let mut seen = std::collections::HashSet::new();
        let mut tab_ids = std::collections::HashSet::new();
        for t in &self.tabs {
            if !tab_ids.insert(t.id) {
                return Err(format!("tab id {} twice", t.id));
            }
            t.root.check()?;
            if !t.root.contains(t.focus) {
                return Err(format!("tab {} focuses {} outside it", t.id, t.focus));
            }
            if t.zoomed && t.root.len() == 1 {
                return Err(format!("tab {} zoomed with one pane", t.id));
            }
            for l in t.root.leaves() {
                if !seen.insert(l) {
                    return Err(format!("pane {l} in two places"));
                }
                if l >= self.next_id {
                    return Err(format!("pane {l} not below next id {}", self.next_id));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_open_close_and_cycle() {
        let mut w = Workspace::new();
        assert_eq!(w.new_tab(), Change::Added(3));
        assert_eq!(w.active, 1);
        w.new_tab();
        assert_eq!(w.active, 2);
        w.cycle_tab(true);
        assert_eq!(w.active, 0);
        w.cycle_tab(false);
        assert_eq!(w.active, 2);
        assert_eq!(w.close_tab(2), Change::Removed(vec![5]));
        assert_eq!(w.active, 1);
        w.check().unwrap();
    }

    #[test]
    fn closing_last_pane_closes_tab_then_reports_last() {
        let mut w = Workspace::new();
        w.new_tab();
        assert_eq!(w.close_pane(), Change::Removed(vec![3]));
        assert_eq!(w.tabs.len(), 1);
        assert_eq!(w.close_pane(), Change::LastClosed);
        w.check().unwrap();
    }

    #[test]
    fn split_focus_and_close_back() {
        let mut w = Workspace::new();
        assert_eq!(w.split(Axis::Row), Change::Added(2));
        assert_eq!(w.focused(), 2);
        assert_eq!(w.focus_dir(Dir::Left), Change::Moved);
        assert_eq!(w.focused(), 1);
        assert_eq!(w.split(Axis::Col), Change::Added(3));
        assert_eq!(w.focus_dir(Dir::Right), Change::Moved);
        assert_eq!(w.focused(), 2);
        w.focus_pane(3);
        assert_eq!(w.close_pane(), Change::Removed(vec![3]));
        assert_eq!(w.focused(), 1);
        w.check().unwrap();
    }

    #[test]
    fn restore_repairs() {
        let bad = vec![
            Tab { id: 1, root: Node::leaf(4), focus: 9, zoomed: false, name: String::new() },
            Tab { id: 1, root: Node::leaf(4), focus: 4, zoomed: false, name: String::new() }, // duplicate pane: dropped
            Tab { id: 1, root: Node::leaf(5), focus: 5, zoomed: false, name: String::new() }, // duplicate tab id: renumbered
        ];
        let w = Workspace::restore(bad, 7);
        w.check().unwrap();
        assert_eq!(w.tabs.len(), 2);
        assert_eq!(w.tabs[0].focus, 4);
        assert_ne!(w.tabs[0].id, w.tabs[1].id);
        assert_eq!(w.active, 1);
        assert_eq!(Workspace::restore(vec![], 0), Workspace::new());
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;

    #[test]
    fn names_trim_and_blank_clears_and_survive_restore() {
        let mut ws = Workspace::new();
        assert!(ws.rename_tab(0, "  Auth  "));
        assert_eq!(ws.tabs[0].name, "Auth");
        assert!(!ws.rename_tab(0, "Auth"), "no change");
        assert!(!ws.rename_tab(5, "x"), "no such tab");
        let back = Workspace::restore(ws.tabs.clone(), 0);
        assert_eq!(back.tabs[0].name, "Auth");
        assert!(ws.rename_tab(0, "   "));
        assert_eq!(ws.tabs[0].name, "");
        // Old sessions without names still load.
        let old = r#"{"id":1,"root":{"Leaf":1},"focus":1,"zoomed":false}"#;
        let tab: Tab = serde_json::from_str(old).unwrap();
        assert_eq!(tab.name, "");
    }
}
