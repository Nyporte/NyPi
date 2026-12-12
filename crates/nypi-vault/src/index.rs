//! The vault's index (decision D77): every Markdown note split along its headings into chunks
//! that can be found and cited one by one (`path#heading`), the `[[links]]` between notes kept
//! as a graph, and a search that ranks chunks by meaning and by words as the episodic memory
//! does, then follows links one step: a note linked to or from a strong hit comes up with it,
//! so asking about a project also brings its servers, people, and playbooks.
//!
//! SQLite keeps only derived chunks and links. Markdown is authoritative (D165).

mod db;
pub use db::VaultIndex;

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use pulldown_cmark::{Event, HeadingLevel, Parser, Tag, TagEnd};
use sha2::{Digest, Sha256};

use crate::vault::slug;

/// A chunk longer than this is split at paragraph breaks.
pub const MAX_CHUNK_CHARS: usize = 1200;
/// The index's own file inside the vault; no tool may name it.
pub const INDEX_FILE: &str = ".index.sqlite";

/// Below this a chunk does not count as found.
const FLOOR: f64 = 0.15;
/// Direct hits whose notes are followed one link out.
const SEEDS: usize = 5;
/// How much a link to a seed multiplies a chunk's own relevance, at a seed relevance of 1.
const GRAPH_BOOST: f64 = 0.6;
/// A linked chunk needs at least this relevance of its own to be boosted.
const GRAPH_FLOOR: f64 = 0.03;
/// A linked note with no relevance of its own comes up at this share of its seed's score.
const GRAPH_SHARE: f64 = 0.35;

/// One addressable piece of a note: a heading and what is under it.
#[derive(Clone, Debug, PartialEq)]
pub struct Chunk {
    /// `path#heading-slug`, numbered when a note repeats a heading or a section was split.
    pub id: String,
    pub heading: String,
    pub text: String,
}

/// A note as the index knows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    /// Relative to the vault.
    pub path: String,
    pub title: String,
    pub summary: String,
    pub kind: String,
    pub status: String,
    pub updated: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub chunks: Vec<Chunk>,
    /// The targets of its `[[links]]`, as written, lowercased.
    pub links: Vec<String>,
}

/// One result of a search.
#[derive(Clone, Debug, PartialEq)]
pub struct VaultHit {
    pub chunk: String,
    pub path: String,
    pub title: String,
    pub heading: String,
    pub snippet: String,
    pub score: f64,
    /// The note whose link brought this one up, when it did not come up by itself.
    pub linked_from: Option<String>,
}

fn sha(input: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(input))
}

fn link_pattern() -> &'static regex::Regex {
    static PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    PATTERN.get_or_init(|| regex::Regex::new(r"\[\[([^\[\]|#]+)(?:#[^\[\]|]*)?(?:\|[^\[\]]*)?\]\]").expect("pattern"))
}

/// A link's target as names are compared: trimmed, lowercased, without `.md`.
fn link_name(target: &str) -> String {
    let name = target.trim().to_lowercase();
    name.strip_suffix(".md").unwrap_or(&name).trim_matches('/').to_string()
}

/// `key: value` lines between the leading `---` lines, and the rest of the note. Lists are
/// `[a, b]`, `a, b`, or `- item` lines under the key.
fn frontmatter(source: &str) -> (BTreeMap<String, Vec<String>>, &str) {
    let mut fields: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Some(rest) = source.strip_prefix("---\n").or_else(|| source.strip_prefix("---\r\n")) else {
        return (fields, source);
    };
    let Some(end) = rest.find("\n---") else { return (fields, source) };
    let (head, body) = rest.split_at(end);
    let body = body["\n---".len()..].trim_start_matches(['-']).trim_start_matches(['\r', '\n']);
    let mut key = String::new();
    for line in head.lines() {
        let trimmed = line.trim();
        if let Some(item) = trimmed.strip_prefix("- ").filter(|_| line.starts_with([' ', '\t', '-']) && !key.is_empty())
        {
            fields.entry(key.clone()).or_default().push(unquote(item));
            continue;
        }
        let Some((name, value)) = trimmed.split_once(':') else { continue };
        key = name.trim().to_lowercase();
        let value = value.trim();
        let values: Vec<String> = match value.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            Some(list) => list.split(',').map(unquote).filter(|v| !v.is_empty()).collect(),
            None if value.is_empty() => Vec::new(),
            None if matches!(key.as_str(), "tags" | "aliases") => {
                value.split(',').map(unquote).filter(|v| !v.is_empty()).collect()
            }
            None => vec![unquote(value)],
        };
        fields.entry(key.clone()).or_default().extend(values);
    }
    (fields, body)
}

fn unquote(text: &str) -> String {
    text.trim().trim_matches(['"', '\'']).trim().to_string()
}

/// Split `text` at paragraph breaks into pieces of at most `MAX_CHUNK_CHARS` characters; a
/// single paragraph longer than that is cut at the limit.
fn split_long(text: &str) -> Vec<String> {
    if text.chars().count() <= MAX_CHUNK_CHARS {
        return vec![text.to_string()];
    }
    let mut pieces: Vec<String> = Vec::new();
    let mut current = String::new();
    for paragraph in text.split("\n\n") {
        let would = current.chars().count() + paragraph.chars().count() + 2;
        if !current.is_empty() && would > MAX_CHUNK_CHARS {
            pieces.push(std::mem::take(&mut current));
        }
        if paragraph.chars().count() > MAX_CHUNK_CHARS {
            let chars: Vec<char> = paragraph.chars().collect();
            for part in chars.chunks(MAX_CHUNK_CHARS) {
                pieces.push(part.iter().collect());
            }
            continue;
        }
        if !current.is_empty() {
            current.push_str("\n\n");
        }
        current.push_str(paragraph);
    }
    if !current.trim().is_empty() {
        pieces.push(current);
    }
    pieces
}

/// Read a note: its frontmatter, its chunks along `#`, `##`, and `###` headings, and its links.
pub fn parse_note(path: &str, source: &str) -> Note {
    let (fields, body) = frontmatter(source);
    let first = |key: &str| fields.get(key).and_then(|values| values.first()).cloned().unwrap_or_default();
    let all = |key: &str| fields.get(key).cloned().unwrap_or_default();

    // Where each heading of the first three levels starts, and what it says.
    let mut headings: Vec<(usize, String)> = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (event, range) in Parser::new(body).into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level: HeadingLevel::H1 | HeadingLevel::H2 | HeadingLevel::H3, .. }) => {
                open = Some((range.start, String::new()));
            }
            Event::Text(text) | Event::Code(text) => {
                if let Some((_, heading)) = open.as_mut() {
                    heading.push_str(&text);
                }
            }
            Event::End(TagEnd::Heading(_)) => headings.extend(open.take()),
            _ => {}
        }
    }
    let stem = path.rsplit('/').next().unwrap_or(path);
    let stem = stem.strip_suffix(".md").unwrap_or(stem).to_string();
    let title = Some(first("title"))
        .filter(|t| !t.is_empty())
        .or_else(|| headings.first().map(|(_, heading)| heading.trim().to_string()).filter(|h| !h.is_empty()))
        .unwrap_or(stem);

    let mut sections: Vec<(String, &str)> = Vec::new();
    let lead_end = headings.first().map_or(body.len(), |(start, _)| *start);
    if !body[..lead_end].trim().is_empty() {
        sections.push((String::new(), &body[..lead_end]));
    }
    for (index, (start, heading)) in headings.iter().enumerate() {
        let end = headings.get(index + 1).map_or(body.len(), |(next, _)| *next);
        sections.push((heading.trim().to_string(), &body[*start..end]));
    }
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut chunks = Vec::new();
    for (heading, text) in sections {
        let base = if heading.is_empty() { "top".to_string() } else { slug(&heading) };
        for piece in split_long(text.trim()) {
            let count = used.entry(base.clone()).or_insert(0);
            *count += 1;
            let id = if *count == 1 { format!("{path}#{base}") } else { format!("{path}#{base}-{count}") };
            chunks.push(Chunk { id, heading: heading.clone(), text: piece });
        }
    }
    // A note consisting only of frontmatter still has a searchable title, summary and tags.
    if chunks.is_empty() {
        chunks.push(Chunk { id: format!("{path}#top"), heading: String::new(), text: String::new() });
    }
    let mut links: Vec<String> =
        link_pattern().captures_iter(body).map(|found| link_name(&found[1])).filter(|l| !l.is_empty()).collect();
    links.sort();
    links.dedup();
    Note {
        path: path.to_string(),
        title,
        summary: first("summary"),
        kind: first("kind"),
        status: first("status"),
        updated: first("updated"),
        tags: all("tags"),
        aliases: all("aliases"),
        chunks,
        links,
    }
}

/// What a chunk is found by and embedded from: its note's title and tags, its heading, its text.
fn embedding_text(note: &Note, chunk: &Chunk) -> String {
    let mut text = note.title.clone();
    if !chunk.heading.is_empty() && chunk.heading != note.title {
        text.push_str(" / ");
        text.push_str(&chunk.heading);
    }
    if !note.tags.is_empty() || !note.aliases.is_empty() {
        text.push_str(&format!(" ({})", note.tags.iter().chain(&note.aliases).cloned().collect::<Vec<_>>().join(", ")));
    }
    if !note.summary.is_empty() {
        text.push('\n');
        text.push_str(&note.summary);
    }
    text.push('\n');
    text.push_str(&chunk.text);
    text
}

/// The start of a chunk, on one line, for a list of results.
fn snippet(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut short: String = flat.chars().take(240).collect();
    if short.len() < flat.len() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::{Vault, WriteMode};

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("vault")).unwrap();
        (dir, vault)
    }

    #[test]
    fn a_note_is_read_into_frontmatter_heading_chunks_and_links() {
        let source = "---\ntitle: Atlas site\nkind: project\ntags: [web, deploy]\naliases:\n  - atlas\n---\n\
            Intro about the site, hosted on [[srv-mini]].\n\n# Deploy\nRun the script. See [[Deploy playbook|the playbook]].\n\n\
            ## Rollback\nRestore the last release.\n\n# Deploy\nA second section of the same name.\n";
        let note = parse_note("30-entities/atlas.md", source);
        assert_eq!((note.title.as_str(), note.kind.as_str()), ("Atlas site", "project"));
        assert_eq!(
            (note.tags.clone(), note.aliases.clone()),
            (vec!["web".to_string(), "deploy".into()], vec!["atlas".to_string()])
        );
        let ids: Vec<&str> = note.chunks.iter().map(|chunk| chunk.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "30-entities/atlas.md#top",
                "30-entities/atlas.md#deploy",
                "30-entities/atlas.md#rollback",
                "30-entities/atlas.md#deploy-2"
            ]
        );
        assert_eq!(note.links, ["deploy playbook", "srv-mini"]);
        assert!(note.chunks[1].text.starts_with("# Deploy"));

        // A long section is split at paragraph breaks, each piece its own chunk.
        let long =
            format!("# Log\n{}", vec!["A paragraph of some length that fills space.".repeat(12); 5].join("\n\n"));
        let split = parse_note("a.md", &long);
        assert!(split.chunks.len() >= 2 && split.chunks.iter().all(|c| c.text.chars().count() <= MAX_CHUNK_CHARS));
        assert_eq!(split.chunks[1].id, "a.md#log-2");
        // Without frontmatter the first heading, or the file's name, is the title.
        assert_eq!(parse_note("x/plain.md", "No heading here.").title, "plain");
    }

    /// Missing, corrupt and incompatible caches all reconstruct the same hits from Markdown.
    #[test]
    fn the_database_is_disposable() {
        let (_dir, vault) = vault();
        vault.write("custom/a.md", "---\ntitle: Alpaca\nsummary: wintergrass\n---\n", WriteMode::Replace).unwrap();
        let file = vault.root().join(INDEX_FILE);
        let hit = || VaultIndex::open(&vault).unwrap().search("wintergrass", 10, None).unwrap();
        let expected = hit();
        assert_eq!(expected[0].title, "Alpaca");
        std::fs::remove_file(&file).unwrap();
        assert_eq!(hit(), expected);
        rusqlite::Connection::open(&file).unwrap().execute_batch("PRAGMA user_version=42").unwrap();
        assert_eq!(hit(), expected);
        std::fs::write(&file, b"not a database").unwrap();
        assert_eq!(hit(), expected);
    }

    /// A background result arriving after any frontmatter input changed cannot win.
    #[test]
    fn a_late_embedding_cannot_restore_an_old_generation() {
        let (_dir, vault) = vault();
        let path = "custom/a.md";
        vault
            .write(path, "---\ntitle: Before\nsummary: first\ntags: [old]\n---\nsame body", WriteMode::Replace)
            .unwrap();
        let mut index = VaultIndex::open(&vault).unwrap();
        let old = index.unembedded("model", 1).unwrap().pop().unwrap();
        vault
            .write(path, "---\ntitle: After\nsummary: second\ntags: [modern]\n---\nsame body", WriteMode::Replace)
            .unwrap();
        index.note_written(&vault, path).unwrap();
        let current = index.unembedded("model", 1).unwrap().pop().unwrap();
        assert!(index.set_vector(&current, "model", &[1.0]).unwrap());
        assert!(!index.set_vector(&old, "model", &[-1.0]).unwrap());
        assert_eq!(index.search("modern", 1, None).unwrap()[0].title, "After");
    }

    #[test]
    fn a_search_finds_chunks_by_words_and_brings_linked_notes_along() {
        let (_dir, vault) = vault();
        let write = |path: &str, text: &str| vault.write(path, text, WriteMode::Replace).unwrap();
        write(
            "30-entities/atlas.md",
            "---\naliases: [atlas]\n---\n# Atlas site\nThe marketing site. Deployed from the main branch to [[srv-mini]].\n",
        );
        write("30-entities/srv-mini.md", "# srv-mini\nA Mac mini in the office, 10.0.0.5, runs Caddy.\n");
        write("20-playbooks/release.md", "# Release checklist\nFor [[atlas]]: tag, build, upload, verify.\n");
        write("30-entities/garden.md", "# Garden\nTomatoes are planted in May.\n");
        let index = VaultIndex::open(&vault).unwrap();

        let hits = index.search("atlas marketing site deploy", 5, None).unwrap();
        assert_eq!(hits[0].path, "30-entities/atlas.md");
        let paths: Vec<&str> = hits.iter().map(|hit| hit.path.as_str()).collect();
        // The server page says nothing about the site, and comes up because the site links to it;
        // the playbook links to the site. The garden is neither relevant nor linked.
        assert!(paths.contains(&"30-entities/srv-mini.md") && paths.contains(&"20-playbooks/release.md"), "{paths:?}");
        assert!(!paths.contains(&"30-entities/garden.md"));
        let server = hits.iter().find(|hit| hit.path == "30-entities/srv-mini.md").unwrap();
        assert_eq!(server.linked_from.as_deref(), Some("30-entities/atlas.md"));
        assert!(server.score < hits[0].score, "a linked note never outranks the hit that brought it");
        assert!(
            index.search("quantum chromodynamics", 5, None).unwrap().is_empty(),
            "nothing relevant, nothing linked"
        );
        assert_eq!(index.neighbors("30-entities/atlas.md").unwrap().len(), 2);
    }

    #[test]
    fn the_index_follows_the_files_and_keeps_vectors_only_for_unchanged_text() {
        let (_dir, vault) = vault();
        vault.write("00-inbox/a.md", "# A\nFirst text.\n", WriteMode::Replace).unwrap();
        let mut index = VaultIndex::open(&vault).unwrap();
        assert_eq!(index.unembedded("model-1", 10).unwrap().len(), 1);
        let pending = index.unembedded("model-1", 10).unwrap().pop().unwrap();
        index.set_vector(&pending, "model-1", &[1.0, 0.0]).unwrap();
        assert!(index.unembedded("model-1", 10).unwrap().is_empty());
        assert_eq!(index.unembedded("model-2", 10).unwrap().len(), 1, "another model's vectors do not count");

        // Opened again, the vector is still there; a query vector from the same model ranks by it.
        let again = VaultIndex::open(&vault).unwrap();
        assert!(again.unembedded("model-1", 10).unwrap().is_empty());
        let by_meaning = again.search("unrelated words", 5, Some(("model-1", &[1.0, 0.0]))).unwrap();
        assert_eq!(by_meaning.len(), 1, "found by its vector alone");

        // Changed text is embedded again; a removed note leaves the index.
        vault.write("00-inbox/a.md", "# A\nOther text.\n", WriteMode::Replace).unwrap();
        index.note_written(&vault, "00-inbox/a.md").unwrap();
        assert_eq!(index.unembedded("model-1", 10).unwrap().len(), 1);
        std::fs::remove_file(vault.root().join("00-inbox/a.md")).unwrap();
        assert_eq!(index.refresh(&vault).unwrap(), 1);
        assert!(index.search("other", 5, None).unwrap().is_empty());
        // The index file is the vault's own: no tool path reaches it.
        assert!(vault.read(INDEX_FILE).is_err());
    }
}
