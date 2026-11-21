//! What Hitch remembers between launches: the open tabs and panes with their requests, saved
//! requests and history. One JSON file, read once at launch and written on a background thread
//! (debounced, atomically via rename), so the UI thread never touches the disk.

use crate::pane::PaneId;
use crate::workspace::Tab;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

/// A request as the editor holds it: the texts the user typed.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestDoc {
    /// Empty for unsaved requests.
    pub name: String,
    pub method: String,
    pub url: String,
    /// `Name: value` lines.
    pub headers: String,
    pub body: String,
}

impl RequestDoc {
    /// The label lists show: the name, else `METHOD url`.
    pub fn label(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if self.url.is_empty() {
            "Untitled".to_string()
        } else {
            format!("{} {}", self.method, self.url)
        }
    }

    /// Same request, ignoring its name.
    pub fn same_request(&self, other: &RequestDoc) -> bool {
        self.method == other.method && self.url == other.url && self.headers == other.headers && self.body == other.body
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryEntry {
    pub doc: RequestDoc,
    pub status: Option<u16>,
    /// Unix seconds.
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub panes: Vec<(PaneId, RequestDoc)>,
    /// Each pane's response share of its height, in thousandths (absent: the default).
    pub response_share: Vec<(PaneId, u16)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Doc {
    pub version: u32,
    pub saved: Vec<RequestDoc>,
    pub history: Vec<HistoryEntry>,
    pub session: Option<Session>,
    pub insecure: bool,
    /// Vim keys in text fields are off (they're on unless turned off).
    pub vim_off: bool,
}

pub const HISTORY_CAP: usize = 200;

impl Doc {
    /// Records a sent request at the front of history, dropping an identical older entry and
    /// anything past the cap.
    pub fn push_history(&mut self, doc: RequestDoc, status: Option<u16>, at: u64) {
        self.history.retain(|h| !h.doc.same_request(&doc));
        self.history.insert(0, HistoryEntry { doc, status, at });
        self.history.truncate(HISTORY_CAP);
    }

    /// Updates the status of the newest history entry for this request.
    pub fn set_history_status(&mut self, doc: &RequestDoc, status: u16) {
        if let Some(h) = self.history.iter_mut().find(|h| h.doc.same_request(doc)) {
            h.status = Some(status);
        }
    }

    /// Saves `doc` under its name, replacing a saved request with the same name.
    pub fn save(&mut self, doc: RequestDoc) {
        match self.saved.iter_mut().find(|s| s.name == doc.name) {
            Some(s) => *s = doc,
            None => self.saved.push(doc),
        }
    }
}

/// Where the file lives: `$HITCH_DATA_DIR`, else `~/Library/Application Support/Hitch` on
/// macOS, `$XDG_DATA_HOME/hitch` or `~/.local/share/hitch` elsewhere.
pub fn default_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("HITCH_DATA_DIR") {
        return PathBuf::from(d);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Hitch")
    } else if let Some(x) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(x).join("hitch")
    } else {
        home.join(".local/share/hitch")
    }
}

/// Reads the store at `dir`; a missing or unreadable file is an empty store (a corrupt one is
/// kept aside as `hitch.json.bad` so nothing is lost). With no store yet, the one from when the
/// app was called Curler is read instead, and saved under the new name on the next write.
pub fn load(dir: &Path) -> Doc {
    let path = dir.join("hitch.json");
    let Ok(text) = std::fs::read_to_string(&path) else { return legacy(dir) };
    match serde_json::from_str(&text) {
        Ok(doc) => doc,
        Err(_) => {
            let _ = std::fs::rename(&path, dir.join("hitch.json.bad"));
            Doc::default()
        }
    }
}

/// The store from before the rename: `curler.json` beside us or in the old `Curler` folder.
fn legacy(dir: &Path) -> Doc {
    let old = [Some(dir.join("curler.json")), dir.parent().map(|p| p.join("Curler/curler.json"))];
    old.into_iter()
        .flatten()
        .find_map(|p| serde_json::from_str(&std::fs::read_to_string(p).ok()?).ok())
        .unwrap_or_default()
}

/// Writes `doc` to `dir` atomically: a temp file, then a rename over the old one.
pub fn write(dir: &Path, doc: &Doc) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_string_pretty(doc).map_err(std::io::Error::other)?;
    let tmp = dir.join("hitch.json.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, dir.join("hitch.json"))
}

/// A background writer. `save` hands it the latest doc; it writes at most every `debounce`,
/// always the newest, and flushes what's pending when dropped.
pub struct Saver {
    tx: Option<mpsc::Sender<Doc>>,
    thread: Option<JoinHandle<()>>,
}

impl Saver {
    pub fn new(dir: PathBuf, debounce: Duration) -> Saver {
        let (tx, rx) = mpsc::channel::<Doc>();
        let thread = std::thread::Builder::new()
            .name("hitch-store".into())
            .spawn(move || {
                while let Ok(mut doc) = rx.recv() {
                    // Coalesce: keep taking newer docs until the debounce passes quietly.
                    loop {
                        match rx.recv_timeout(debounce) {
                            Ok(newer) => doc = newer,
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    if let Err(e) = write(&dir, &doc) {
                        eprintln!("hitch: couldn't save state: {e}");
                    }
                }
            })
            .ok();
        Saver { tx: Some(tx), thread }
    }

    pub fn save(&self, doc: Doc) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(doc);
        }
    }

    /// Writes anything pending and waits for it.
    pub fn flush(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pane::{Axis, Node};

    fn tmpdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hitch-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trips_through_disk() {
        let dir = tmpdir("rt");
        let mut doc = Doc::default();
        let req = RequestDoc { name: "".into(), method: "POST".into(), url: "http://x".into(), headers: "A: b".into(), body: "{a:1}".into() };
        doc.push_history(req.clone(), Some(200), 5);
        doc.save(RequestDoc { name: "Create".into(), ..req.clone() });
        let mut root = Node::leaf(1);
        root.split(1, Axis::Row, 2);
        doc.session = Some(Session { tabs: vec![Tab { id: 9, root, focus: 2, zoomed: true, name: "API".into() }], active: 0, panes: vec![(1, req.clone()), (2, RequestDoc::default())], response_share: vec![(1, 400)] });
        write(&dir, &doc).unwrap();
        assert_eq!(load(&dir), doc);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saver_writes_latest_on_drop() {
        let dir = tmpdir("saver");
        {
            let s = Saver::new(dir.clone(), Duration::from_millis(20));
            for i in 0..5 {
                s.save(Doc { version: i, ..Doc::default() });
            }
        }
        assert_eq!(load(&dir).version, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_curler_store_comes_over() {
        let root = tmpdir("legacy");
        let (old, new) = (root.join("Curler"), root.join("Hitch"));
        let doc = Doc { version: 7, ..Doc::default() };
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("curler.json"), serde_json::to_string(&doc).unwrap()).unwrap();
        assert_eq!(load(&new), doc);
        write(&new, &Doc { version: 8, ..Doc::default() }).unwrap();
        assert_eq!(load(&new).version, 8, "once saved, the new store wins");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn corrupt_file_is_set_aside() {
        let dir = tmpdir("bad");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hitch.json"), "{nope").unwrap();
        assert_eq!(load(&dir), Doc::default());
        assert!(dir.join("hitch.json.bad").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_dedupes_and_caps() {
        let mut doc = Doc::default();
        let r = |u: &str| RequestDoc { method: "GET".into(), url: u.into(), ..Default::default() };
        doc.push_history(r("a"), None, 1);
        doc.push_history(r("b"), None, 2);
        doc.push_history(r("a"), None, 3);
        assert_eq!(doc.history.iter().map(|h| h.doc.url.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        for i in 0..300 {
            doc.push_history(r(&i.to_string()), None, i);
        }
        assert_eq!(doc.history.len(), HISTORY_CAP);
    }
}
