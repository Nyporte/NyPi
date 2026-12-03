//! A session's tree as a whole: shown with its branches and labels (Pi's `getTree`), and copied
//! into a session of its own, along one path or empty.

use super::*;

impl SessionStore {
    /// The newest label on each entry, with when it was set; a label without text clears it.
    fn labels(&self) -> HashMap<String, (String, String)> {
        let mut labels = HashMap::new();
        for entry in &self.entries {
            if let Entry::Other { meta, raw } = entry
                && raw["type"] == "label"
                && let Some(target) = raw["targetId"].as_str()
            {
                match raw["label"].as_str().filter(|l| !l.is_empty()) {
                    Some(label) => labels.insert(target.to_string(), (label.to_string(), meta.timestamp.clone())),
                    None => labels.remove(target),
                };
            }
        }
        labels
    }

    /// The whole tree as Pi's `getTree` gives it: each node's entry, its children oldest first,
    /// and its label. Built from the leaves up, without recursion: an unbranched session is one
    /// chain as deep as it is long.
    pub fn tree_json(&self) -> Vec<Value> {
        let labels = self.labels();
        let mut children: Vec<Vec<(String, Value)>> = vec![Vec::new(); self.entries.len()];
        let mut roots = Vec::new();
        for (index, entry) in self.entries.iter().enumerate().rev() {
            let mut kids = std::mem::take(&mut children[index]);
            kids.sort_by(|a, b| a.0.cmp(&b.0));
            let mut node = serde_json::Map::new();
            node.insert("entry".into(), entry.to_json());
            node.insert("children".into(), Value::Array(kids.into_iter().map(|(_, n)| n).collect()));
            if let Some((label, at)) = labels.get(entry.id()) {
                node.insert("label".into(), Value::String(label.clone()));
                node.insert("labelTimestamp".into(), Value::String(at.clone()));
            }
            let item = (entry.meta().timestamp.clone(), Value::Object(node));
            match entry.meta().parent_id.as_deref().filter(|p| *p != entry.id()).and_then(|p| self.by_id.get(p)) {
                // A parent always comes earlier in the file, so it has not been built yet.
                Some(&parent) if parent < index => children[parent].push(item),
                _ => roots.push(item.1),
            }
        }
        roots.reverse();
        roots
    }

    /// A new session holding only the path from the root to `leaf_id`, naming this one as its
    /// parent (Pi's `createBranchedSession`). Labels on the path come along, re-created at its
    /// end, so the entries that followed a label are re-chained past it.
    pub fn branched(&self, leaf_id: &str) -> anyhow::Result<SessionStore> {
        if !self.by_id.contains_key(leaf_id) {
            bail!("Entry {leaf_id} not found");
        }
        let mut store = if self.is_persistent() {
            let mut store = Self::create(Path::new(""), Path::new(&self.header.cwd));
            store.path = self.path.with_file_name(store.path.file_name().unwrap_or_default());
            store.header.parent_session = Some(self.path.display().to_string());
            store
        } else {
            Self::ephemeral(Path::new(&self.header.cwd))
        };
        store.scrubber = self.scrubber.clone();
        // Collected first and written at once: a write and a sync for each entry of a long
        // conversation would hold it for many seconds.
        let mut copied: Vec<Entry> = Vec::new();
        let mut parent: Option<String> = None;
        let mut skipped_labels: Vec<String> = Vec::new();
        let mut moved: HashMap<String, String> = HashMap::new();
        for entry in self.path_to(Some(leaf_id)) {
            if entry.kind() == "label" {
                skipped_labels.push(entry.id().to_string());
                continue;
            }
            for label in skipped_labels.drain(..) {
                moved.insert(label, entry.id().to_string());
            }
            let mut entry = entry.clone();
            entry.set_parent(parent.clone());
            if let Entry::Compaction { first_kept_entry_id, .. } = &mut entry
                && let Some(next) = moved.get(first_kept_entry_id)
            {
                *first_kept_entry_id = next.clone();
            }
            parent = Some(entry.id().to_string());
            copied.push(entry);
        }
        store.append_all(copied)?;
        let mut labels: Vec<(String, (String, String))> =
            self.labels().into_iter().filter(|(target, _)| store.by_id.contains_key(target)).collect();
        labels.sort_by(|a, b| a.1.1.cmp(&b.1.1));
        let mut relabeled: Vec<Entry> = Vec::new();
        for (target, (label, at)) in labels {
            let mut meta = Meta { timestamp: at, ..store.next_meta() };
            if let Some(before) = relabeled.last() {
                meta.parent_id = Some(before.id().to_string());
            }
            let raw = serde_json::json!({
                "type": "label", "id": meta.id, "parentId": meta.parent_id, "timestamp": meta.timestamp,
                "targetId": target, "label": label,
            });
            relabeled.push(Entry::Other { meta, raw });
        }
        store.append_all(relabeled)?;
        Ok(store)
    }

    /// A new, empty session naming this one as its parent (Pi's fork before the first message).
    pub fn new_child(&self) -> SessionStore {
        let mut store = Self::create(Path::new(""), Path::new(&self.header.cwd));
        store.scrubber = self.scrubber.clone();
        if self.is_persistent() {
            store.path = self.path.with_file_name(store.path.file_name().unwrap_or_default());
            store.header.parent_session = Some(self.path.display().to_string());
        } else {
            store.path = PathBuf::new();
        }
        store
    }
}
