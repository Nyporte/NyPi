//! What the user hands Lucia beside their words (decision D141): images and files, kept once in
//! the vault's `attachments/` and named everywhere else by a small record (`UserAttachment`: the
//! vault path, a name, the type read from the bytes, the size). The board's upload, Telegram's
//! photos and documents, and a message's list all come through here, so there is one way an
//! attachment is checked, one way its type is told, and one way it is put before a model:
//!
//! - `store` keeps uploaded bytes (`Vault::attach`) and says what they are; `check` takes a list a
//!   client sent and keeps only what is really in `attachments/`, its type and size read again
//!   from the disk, never from the client.
//! - `materialize` puts a message's attachments before a model NyPi prompts itself: a raster
//!   image within `MAX_INLINE_IMAGE_BYTES` as an image block, every file as a line with its vault
//!   path (and, where the run works on this computer, where it is on disk), and a small text file
//!   as a scrubbed excerpt, so a pasted log is read at once.
//! - `acp_prompt` puts the same before a coding agent over ACP: an image as ACP's own `image`
//!   block when the agent said at `initialize` that it takes them (`PromptCapabilities`), else the
//!   text alone, which names every file already.
//! - `strip_images` takes an image's bytes out of what is kept once its turn is over, leaving the
//!   line that names it, so no history holds base64 and no image is sent again on every turn.

use std::path::Path;

use base64::Engine;
use nypi_ai::{ContentBlock, Message};
use nypi_vault::secrets::LiveScrubber;
use nypi_vault::vault::{Vault, VaultError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// At most this many attachments go with one message.
pub const MAX_PER_MESSAGE: usize = 8;
/// The largest file taken as an attachment (the board's upload, a Telegram download).
pub const MAX_UPLOAD_BYTES: u64 = 20 << 20;
/// The largest image put before a model as an image: what every provider takes.
pub const MAX_INLINE_IMAGE_BYTES: u64 = 8 << 20;
/// A text file at most this large is put before the model whole, as an excerpt.
pub const MAX_EXCERPT_BYTES: u64 = 32 << 10;
/// How much of a file is read to tell what it is.
const SNIFF_BYTES: usize = 8 << 10;
/// The longest name an attachment keeps.
const MAX_NAME_CHARS: usize = 120;
/// The label an inline image's bytes follow, which stays when they are taken out.
const IMAGE_LABEL: &str = "[Attached image: ";

/// The raster image types a browser shows without running anything, and a model takes.
pub const RASTER_IMAGES: [&str; 5] = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"];

/// One file the user attached, as every plane and log names it: never its bytes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UserAttachment {
    /// Where it is in the vault: `attachments/<name>`.
    pub path: String,
    /// What the user called it.
    pub name: String,
    /// What its bytes are (`sniff`), never what a client said.
    pub mime_type: String,
    pub bytes: u64,
}

/// Whether `mime` is a raster image, the only kind the board shows inline and a model is shown.
pub fn is_raster_image(mime: &str) -> bool {
    RASTER_IMAGES.contains(&mime)
}

/// Whether `mime` is text a model can read as it is.
pub fn is_text(mime: &str) -> bool {
    mime.starts_with("text/")
        || matches!(mime, "application/json" | "application/xml" | "application/yaml" | "image/svg+xml")
}

/// What `head` (the first bytes of a file, or all of it when `whole`) is, by its bytes: a raster
/// image or a PDF by its signature, text when it is UTF-8 with no NUL (its kind then by `name`'s
/// extension), and `application/octet-stream` otherwise. A name never makes bytes an image.
pub fn sniff(head: &[u8], name: &str, whole: bool) -> &'static str {
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"\x89PNG\r\n\x1a\n") {
        return "image/png";
    }
    if starts(&[0xFF, 0xD8, 0xFF]) {
        return "image/jpeg";
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return "image/gif";
    }
    if head.len() >= 12 && &head[..4] == b"RIFF" && &head[8..12] == b"WEBP" {
        return "image/webp";
    }
    if head.len() >= 26 && starts(b"BM") && head[14..18].iter().any(|byte| *byte != 0) {
        return "image/bmp";
    }
    if starts(b"%PDF-") {
        return "application/pdf";
    }
    if looks_like_text(head, whole) {
        return text_kind(name);
    }
    "application/octet-stream"
}

/// UTF-8 with no NUL; a character the head cut in two at its end does not count against it.
fn looks_like_text(head: &[u8], whole: bool) -> bool {
    if head.contains(&0) {
        return false;
    }
    match std::str::from_utf8(head) {
        Ok(_) => true,
        Err(error) => !whole && error.error_len().is_none(),
    }
}

/// The kind of a text file, by its name's extension.
fn text_kind(name: &str) -> &'static str {
    let extension = Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match extension.as_str() {
        "md" | "markdown" => "text/markdown",
        "json" | "jsonl" | "ndjson" => "application/json",
        "csv" => "text/csv",
        "tsv" => "text/tab-separated-values",
        "html" | "htm" => "text/html",
        "svg" => "image/svg+xml",
        "xml" => "application/xml",
        "js" | "mjs" | "cjs" => "text/javascript",
        "css" => "text/css",
        "yaml" | "yml" => "application/yaml",
        _ => "text/plain",
    }
}

/// A name fit to keep: its last part only, no control characters, not hidden, not too long (the
/// extension kept), `attachment` when nothing is left.
pub fn clean_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim().to_string();
    if cleaned.is_empty() {
        return "attachment".into();
    }
    if cleaned.chars().count() <= MAX_NAME_CHARS {
        return cleaned;
    }
    let (stem, extension) = match cleaned.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && extension.chars().count() <= 16 => {
            (stem.to_string(), format!(".{extension}"))
        }
        _ => (cleaned.clone(), String::new()),
    };
    let keep = MAX_NAME_CHARS.saturating_sub(extension.chars().count());
    format!("{}{extension}", stem.chars().take(keep).collect::<String>())
}

/// Keep `bytes` the user gave as `name` in the vault's attachments, and say what they are.
pub fn store(vault: &Vault, name: &str, bytes: &[u8]) -> Result<UserAttachment, VaultError> {
    if bytes.len() as u64 > MAX_UPLOAD_BYTES {
        return Err(VaultError::Refused(format!(
            "{} is too large to attach ({} bytes; at most {})",
            clean_name(name),
            bytes.len(),
            MAX_UPLOAD_BYTES
        )));
    }
    let name = clean_name(name);
    let path = vault.attach(&name, bytes)?;
    let stored = path.rsplit('/').next().unwrap_or(&name).to_string();
    let mime = sniff(bytes, &stored, true);
    Ok(UserAttachment { path, name, mime_type: mime.into(), bytes: bytes.len() as u64 })
}

/// The attachment at `path` as the disk has it: its type read from its bytes, its size, and
/// `name` (cleaned) or its file's name.
pub fn look_up(vault: &Vault, path: &str, name: Option<&str>) -> Result<UserAttachment, VaultError> {
    let (head, size) = vault.attachment_head(path, SNIFF_BYTES)?;
    let stored = path.rsplit('/').next().unwrap_or_default();
    let mime = sniff(&head, stored, size as usize <= SNIFF_BYTES);
    let name = name.map(clean_name).filter(|name| name != "attachment").unwrap_or_else(|| stored.to_string());
    Ok(UserAttachment { path: path.to_string(), name, mime_type: mime.into(), bytes: size })
}

/// The attachments a client sent with a message, as they really are (decision D141): at most
/// `MAX_PER_MESSAGE`, each a file in `attachments/` (`Vault::read_attachment`'s rules), its type
/// and size read again from the disk; one named twice is kept once. Why not, otherwise.
pub fn check(vault: &Vault, given: &[UserAttachment]) -> Result<Vec<UserAttachment>, String> {
    if given.len() > MAX_PER_MESSAGE {
        return Err(format!("at most {MAX_PER_MESSAGE} attachments go with one message, not {}", given.len()));
    }
    let mut checked: Vec<UserAttachment> = Vec::new();
    for attachment in given {
        if checked.iter().any(|kept| kept.path == attachment.path) {
            continue;
        }
        let name = Some(attachment.name.as_str()).filter(|name| !name.trim().is_empty());
        let found = look_up(vault, &attachment.path, name).map_err(|error| match error {
            VaultError::NotFound(_) => format!("no attachment at {}", attachment.path),
            other => other.to_string(),
        })?;
        checked.push(found);
    }
    Ok(checked)
}

/// `check` for attachments named by their vault paths alone (the Principal's `start_task`).
pub fn check_paths(vault: &Vault, paths: &[String]) -> Result<Vec<UserAttachment>, String> {
    let given: Vec<UserAttachment> =
        paths.iter().map(|path| UserAttachment { path: path.trim().to_string(), ..Default::default() }).collect();
    check(vault, &given)
}

/// The vault of NyPi's home at `vault_root`, for reading attachments, when there is one.
pub fn vault_at(vault_root: &Path) -> Result<Vault, VaultError> {
    Vault::open_existing(vault_root)
}

/// What a line about attachments reads in a user's words when they sent none: the files' names,
/// so a message of attachments alone still says something in a list, a log, or a topic.
pub fn summary(attachments: &[UserAttachment]) -> String {
    let names: Vec<&str> = attachments.iter().map(|attachment| attachment.name.as_str()).collect();
    match names.len() {
        0 => String::new(),
        1 => format!("[Attached {}]", names[0]),
        _ => format!("[Attached {}]", names.join(", ")),
    }
}

/// The user's words for a list, a log, or a topic: their text, or the attachments' names when
/// they wrote nothing.
pub fn words_or_summary(text: &str, attachments: &[UserAttachment]) -> String {
    match text.trim().is_empty() {
        true => summary(attachments),
        false => text.trim().to_string(),
    }
}

/// How a message's attachments are put before a model NyPi prompts itself.
pub struct Materialize<'a> {
    /// The vault of NyPi's home (`Paths::vault`).
    pub vault_root: &'a Path,
    /// The run works on this computer, so the files' places on disk are worth naming. A run on
    /// another device is told only vault paths, which it reads through the vault's tools.
    pub local: bool,
    /// What every excerpt goes through before a model sees it.
    pub scrubber: &'a LiveScrubber,
    pub prompts: &'a crate::prompt_book::PromptBook,
}

/// A message's attachments as a model is shown them: `note` (the list, said after the user's
/// words in the message's first block) and the blocks that follow (excerpts, and each image
/// after the line that labels it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Materialized {
    pub note: String,
    pub blocks: Vec<ContentBlock>,
}

impl Materialized {
    /// Put them on `message`, a user message: the note after the words of its first block (or as
    /// its words, when there were none), the rest after it, before anything else is added.
    pub fn onto(self, message: &mut Message) {
        let Message::User(user) = message else { return };
        if !self.note.is_empty() {
            match user.content.iter_mut().find(|block| matches!(block, ContentBlock::Text { .. })) {
                Some(ContentBlock::Text { text, .. }) if text.trim().is_empty() => *text = self.note,
                Some(ContentBlock::Text { text, .. }) => {
                    text.push_str("\n\n");
                    text.push_str(&self.note);
                }
                _ => user.content.insert(0, ContentBlock::text(self.note)),
            }
        }
        let at =
            user.content.iter().position(|block| matches!(block, ContentBlock::Text { .. })).map_or(0, |at| at + 1);
        for (offset, block) in self.blocks.into_iter().enumerate() {
            user.content.insert(at + offset, block);
        }
    }
}

/// `attachments` as a model NyPi prompts itself is shown them (see `Materialized`). A file that
/// cannot be read is named with why; nothing here fails the turn.
pub fn materialize(attachments: &[UserAttachment], how: &Materialize<'_>) -> Materialized {
    if attachments.is_empty() {
        return Materialized::default();
    }
    let vault = vault_at(how.vault_root);
    let mut lines = Vec::new();
    let mut excerpts = Vec::new();
    let mut images = Vec::new();
    for attachment in attachments {
        let mut line = format!(
            "- {} ({}, {}): vault path {}",
            attachment.name,
            attachment.mime_type,
            human_size(attachment.bytes),
            attachment.path
        );
        if how.local
            && let Ok(vault) = &vault
        {
            line.push_str(&format!("; on this computer at {}", vault.root().join(&attachment.path).display()));
        }
        let vault = match &vault {
            Ok(vault) => vault,
            Err(error) => {
                lines.push(format!("{line} (it could not be read: {error})"));
                continue;
            }
        };
        if is_raster_image(&attachment.mime_type) {
            if attachment.bytes > MAX_INLINE_IMAGE_BYTES {
                line.push_str(&format!(
                    " (too large to show here: images up to {} are shown)",
                    human_size(MAX_INLINE_IMAGE_BYTES)
                ));
            } else {
                match vault.read_attachment(&attachment.path, MAX_INLINE_IMAGE_BYTES) {
                    Ok(bytes) => {
                        line.push_str(" (shown below)");
                        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        images.push(ContentBlock::text(image_label(attachment)));
                        images.push(ContentBlock::Image { data, mime_type: attachment.mime_type.clone() });
                    }
                    Err(error) => line.push_str(&format!(" (it could not be read: {error})")),
                }
            }
        } else if is_text(&attachment.mime_type) && attachment.bytes <= MAX_EXCERPT_BYTES {
            match vault.read_attachment(&attachment.path, MAX_EXCERPT_BYTES) {
                Ok(bytes) => {
                    line.push_str(" (its text is below)");
                    let text = how.scrubber.scrub(&String::from_utf8_lossy(&bytes));
                    let name = attachment.name.replace('"', "'");
                    excerpts.push(ContentBlock::text(format!(
                        "\n\n<attached_file name=\"{name}\" path=\"{}\">\n{}\n</attached_file>",
                        attachment.path,
                        text.trim_end()
                    )));
                }
                Err(error) => line.push_str(&format!(" (it could not be read: {error})")),
            }
        }
        lines.push(line);
    }
    let note = how.prompts.render("user-attachments", &[("list", &lines.join("\n"))]);
    excerpts.extend(images);
    Materialized { note, blocks: excerpts }
}

/// A user message of `text` with `attachments` put on it as `materialize` says.
pub fn user_message(text: &str, attachments: &[UserAttachment], how: &Materialize<'_>) -> Message {
    let mut message = Message::user_text(text.trim());
    materialize(attachments, how).onto(&mut message);
    message
}

/// The line an inline image follows; it stays, as the image's placeholder, once the bytes go.
fn image_label(attachment: &UserAttachment) -> String {
    format!("\n\n{IMAGE_LABEL}{} ({})]", attachment.name, attachment.path)
}

/// Take every image's bytes out of the user messages of `messages`: an image the line before it
/// labels (`materialize`'s) leaves that line; any other becomes a line of its own. Whether any
/// was taken out.
pub fn strip_images(messages: &mut [Message]) -> bool {
    let mut changed = false;
    for message in messages {
        let Message::User(user) = message else { continue };
        if !user.content.iter().any(|block| matches!(block, ContentBlock::Image { .. })) {
            continue;
        }
        changed = true;
        let mut kept: Vec<ContentBlock> = Vec::with_capacity(user.content.len());
        // A label stands for the one image right after it, never for a second.
        let mut label = false;
        for block in std::mem::take(&mut user.content) {
            match block {
                ContentBlock::Image { mime_type, .. } => {
                    if !label {
                        kept.push(ContentBlock::text(format!("\n\n{IMAGE_LABEL}{mime_type}]")));
                    }
                    label = false;
                }
                other => {
                    label =
                        matches!(&other, ContentBlock::Text { text, .. } if text.trim_start().starts_with(IMAGE_LABEL));
                    kept.push(other);
                }
            }
        }
        user.content = kept;
    }
    changed
}

/// The images of the user messages of `messages`, in order: their type and base64 data.
pub fn images_of(messages: &[Message]) -> Vec<(String, String)> {
    messages
        .iter()
        .filter_map(|message| match message {
            Message::User(user) => Some(&user.content),
            _ => None,
        })
        .flatten()
        .filter_map(|block| match block {
            ContentBlock::Image { data, mime_type } => Some((mime_type.clone(), data.clone())),
            _ => None,
        })
        .collect()
}

/// What a coding agent said at `initialize` it takes in a prompt (ACP's `promptCapabilities`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PromptCapabilities {
    pub image: bool,
}

impl PromptCapabilities {
    /// As an agent's answer to `initialize` says, under `agentCapabilities` as the protocol puts
    /// them, or at the top as some agents do. Nothing said is nothing offered.
    pub fn of(initialize: &Value) -> PromptCapabilities {
        let said = |caps: &Value| caps["image"].as_bool() == Some(true);
        PromptCapabilities {
            image: said(&initialize["agentCapabilities"]["promptCapabilities"])
                || said(&initialize["promptCapabilities"]),
        }
    }
}

/// A `session/prompt`'s `prompt`: `text`, then each image of `messages` as ACP's `image` block
/// when the agent takes images. Without, the text alone, which names every attachment already.
pub fn acp_prompt(text: &str, messages: &[Message], capabilities: PromptCapabilities) -> Value {
    let mut blocks = vec![json!({ "type": "text", "text": text })];
    if capabilities.image {
        for (mime_type, data) in images_of(messages) {
            blocks.push(json!({ "type": "image", "mimeType": mime_type, "data": data }));
        }
    }
    Value::Array(blocks)
}

/// A size as people read it.
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let bytes_f = bytes as f64;
    if bytes_f < KB {
        format!("{bytes} B")
    } else if bytes_f < KB * KB {
        format!("{:.1} KB", bytes_f / KB)
    } else {
        format!("{:.1} MB", bytes_f / (KB * KB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR-rest-of-a-tiny-png";

    fn vault() -> (tempfile::TempDir, Vault) {
        let dir = tempfile::tempdir().unwrap();
        let vault = Vault::open(&dir.path().join("vault")).unwrap();
        (dir, vault)
    }

    fn scrubber() -> LiveScrubber {
        use nypi_vault::secrets::{Handle, Secret, SecretScrubber};
        LiveScrubber::fixed(SecretScrubber::new([(
            Handle::parse("cred://x/y").unwrap(),
            Secret::new("hunter2-secret"),
        )]))
    }

    /// A file is what its bytes are, never what its name or a client says (decision D141).
    #[test]
    fn a_file_is_what_its_bytes_are() {
        assert_eq!(sniff(PNG, "x.txt", true), "image/png");
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0], "x", true), "image/jpeg");
        assert_eq!(sniff(b"GIF89a....", "x", true), "image/gif");
        assert_eq!(sniff(b"RIFF\x10\0\0\0WEBPVP8 ", "x", true), "image/webp");
        let mut bmp = b"BM".to_vec();
        bmp.extend([0u8; 12]);
        bmp.extend([40, 0, 0, 0]);
        bmp.extend([0u8; 10]);
        assert_eq!(sniff(&bmp, "x.bmp", true), "image/bmp");
        assert_eq!(sniff(b"%PDF-1.7\n...", "x", true), "application/pdf");
        assert_eq!(sniff(b"plain words\n", "notes.md", true), "text/markdown");
        assert_eq!(sniff(b"{\"a\": 1}", "data.json", true), "application/json");
        assert_eq!(sniff(b"a,b\n1,2\n", "table.csv", true), "text/csv");
        assert_eq!(sniff(b"<svg onload=alert(1)>", "logo.svg", true), "image/svg+xml");
        assert_eq!(sniff(b"<html>", "page.html", true), "text/html");
        assert_eq!(sniff(b"ERROR at line 3", "server.log", true), "text/plain");
        assert_eq!(sniff("héllo".as_bytes(), "x", true), "text/plain");
        // A name never makes bytes an image.
        assert_eq!(sniff(b"\0\x01\x02binary", "photo.png", true), "application/octet-stream");
        assert_eq!(sniff(b"not a png at all", "photo.png", true), "text/plain");
        // A head that cuts a character in two is still text; a whole file that ends so is not.
        let cut = &"héllo".as_bytes()[..2];
        assert_eq!(sniff(cut, "x", false), "text/plain");
        assert_eq!(sniff(cut, "x", true), "application/octet-stream");
        assert!(is_raster_image("image/png") && !is_raster_image("image/svg+xml"));
    }

    #[test]
    fn a_name_is_cleaned_to_one_plain_part() {
        assert_eq!(clean_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_name("C:\\Users\\me\\shot.png"), "shot.png");
        assert_eq!(clean_name(".hidden"), "hidden");
        assert_eq!(clean_name("a\nb\u{7}.txt"), "ab.txt");
        assert_eq!(clean_name("  "), "attachment");
        let long = format!("{}.png", "x".repeat(300));
        let cleaned = clean_name(&long);
        assert!(cleaned.ends_with(".png") && cleaned.chars().count() == MAX_NAME_CHARS, "{cleaned}");
    }

    /// What a client sends is kept only as the disk has it: its type and size read again, its
    /// path inside `attachments/`, and at most `MAX_PER_MESSAGE` of them.
    #[test]
    fn a_list_a_client_sent_is_checked_against_the_disk() {
        let (_dir, vault) = vault();
        let shot = store(&vault, "shot.png", PNG).unwrap();
        assert_eq!(
            shot,
            UserAttachment {
                path: "attachments/shot.png".into(),
                name: "shot.png".into(),
                mime_type: "image/png".into(),
                bytes: PNG.len() as u64,
            }
        );
        let claimed =
            UserAttachment { mime_type: "text/html".into(), bytes: 1, name: "Q3 <draft>.png".into(), ..shot.clone() };
        let checked = check(&vault, &[claimed.clone(), claimed]).unwrap();
        assert_eq!(checked.len(), 1, "one named twice is kept once");
        assert_eq!((checked[0].mime_type.as_str(), checked[0].bytes), ("image/png", PNG.len() as u64));
        assert_eq!(checked[0].name, "Q3 <draft>.png", "the name is the user's, escaped wherever it is shown");

        vault.write("00-inbox/private.md", "private", nypi_vault::vault::WriteMode::Replace).unwrap();
        for path in ["00-inbox/private.md", "attachments/../00-inbox/private.md", "/etc/passwd", "attachments/none"] {
            let given = UserAttachment { path: path.into(), ..Default::default() };
            assert!(check(&vault, &[given]).is_err(), "{path}");
        }
        let many: Vec<UserAttachment> = (0..=MAX_PER_MESSAGE).map(|_| shot.clone()).collect();
        assert!(check(&vault, &many).unwrap_err().contains("at most"));
        assert_eq!(check_paths(&vault, &["attachments/shot.png".into()]).unwrap()[0].mime_type, "image/png");
        assert!(store(&vault, "big.bin", &vec![0u8; MAX_UPLOAD_BYTES as usize + 1]).is_err());
    }

    /// A model is shown an image as an image, a small text file as a scrubbed excerpt, and every
    /// file by its vault path, and its place on disk only where the run works on this computer.
    #[test]
    fn a_model_is_shown_images_and_excerpts() {
        let (dir, vault) = vault();
        let prompts = crate::prompt_book::PromptBook::at(&dir.path().join("prompt"));
        let scrubber = scrubber();
        let shot = store(&vault, "shot.png", PNG).unwrap();
        let log = store(&vault, "server.log", b"boom: token hunter2-secret\n").unwrap();
        let pdf = store(&vault, "paper.pdf", b"%PDF-1.4 ...").unwrap();
        let how = Materialize { vault_root: vault.root(), local: true, scrubber: &scrubber, prompts: &prompts };
        let message = user_message("What broke?", &[shot.clone(), log, pdf], &how);
        let Message::User(user) = &message else { panic!() };
        let ContentBlock::Text { text: first, .. } = &user.content[0] else { panic!("{:?}", user.content) };
        assert!(first.starts_with("What broke?\n\n"), "{first}");
        assert!(first.contains("- shot.png (image/png, 35 B): vault path attachments/shot.png; on this computer at "));
        assert!(first.contains(&vault.root().join("attachments/paper.pdf").display().to_string()));
        assert!(first.contains("server.log (text/plain") && first.contains("(its text is below)"));
        let text = nypi_ai::text_of(&user.content);
        assert!(text.contains("<attached_file name=\"server.log\"") && text.contains("[REDACTED:cred://x/y]"));
        assert!(!text.contains("hunter2-secret"), "an excerpt is scrubbed");
        let images = images_of(std::slice::from_ref(&message));
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].0, "image/png");
        assert_eq!(base64::engine::general_purpose::STANDARD.decode(&images[0].1).unwrap(), PNG);

        // On another device: vault paths only, never a path of this computer.
        let away = Materialize { local: false, ..how };
        let message = user_message("", &[shot], &away);
        let text = match &message {
            Message::User(user) => nypi_ai::text_of(&user.content),
            _ => unreachable!(),
        };
        assert!(text.contains("vault path attachments/shot.png") && !text.contains("; on this computer at"), "{text}");
        assert!(!text.contains(&dir.path().display().to_string()));
    }

    /// An image too large to show is named with its size, and the turn goes on.
    #[test]
    fn an_image_too_large_is_named_not_shown() {
        let (dir, vault) = vault();
        let prompts = crate::prompt_book::PromptBook::at(&dir.path().join("prompt"));
        let scrubber = scrubber();
        let mut big = PNG.to_vec();
        big.resize(MAX_INLINE_IMAGE_BYTES as usize + 10, 0);
        let huge = store(&vault, "huge.png", &big).unwrap();
        let how = Materialize { vault_root: vault.root(), local: false, scrubber: &scrubber, prompts: &prompts };
        let made = materialize(&[huge], &how);
        assert!(made.note.contains("too large to show here"), "{}", made.note);
        assert!(made.blocks.is_empty());
    }

    /// Once its turn is over an image's bytes go, and the line that labels it stays.
    #[test]
    fn images_leave_only_their_labels_behind() {
        let (dir, vault) = vault();
        let prompts = crate::prompt_book::PromptBook::at(&dir.path().join("prompt"));
        let scrubber = scrubber();
        let shot = store(&vault, "shot.png", PNG).unwrap();
        let how = Materialize { vault_root: vault.root(), local: false, scrubber: &scrubber, prompts: &prompts };
        let mut messages = vec![user_message("look", &[shot], &how)];
        if let Message::User(user) = &mut messages[0] {
            user.content.push(ContentBlock::Image { data: "AAAA".into(), mime_type: "image/gif".into() });
        }
        assert!(strip_images(&mut messages));
        let json = serde_json::to_string(&messages).unwrap();
        assert!(!json.contains("\"image\"") && !json.contains("AAAA"), "{json}");
        let text = match &messages[0] {
            Message::User(user) => nypi_ai::text_of(&user.content),
            _ => unreachable!(),
        };
        assert!(text.contains("[Attached image: shot.png (attachments/shot.png)]"), "{text}");
        assert!(text.contains("[Attached image: image/gif]"), "{text}");
        assert!(!strip_images(&mut messages), "nothing is left to take out");
    }

    /// An agent that takes images gets ACP's own image blocks; one that does not, the text alone.
    #[test]
    fn an_agent_gets_images_only_when_it_said_it_takes_them() {
        let message = {
            let mut message = Message::user_text("see [Attached image: a.png (attachments/a.png)]");
            if let Message::User(user) = &mut message {
                user.content.push(ContentBlock::Image { data: "QUJD".into(), mime_type: "image/png".into() });
            }
            message
        };
        let agy = json!({ "protocolVersion": 1, "agentCapabilities": {
            "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true } } });
        let caps = PromptCapabilities::of(&agy);
        assert!(caps.image);
        let prompt = acp_prompt("see", std::slice::from_ref(&message), caps);
        assert_eq!(
            prompt,
            json!([{ "type": "text", "text": "see" }, { "type": "image", "mimeType": "image/png", "data": "QUJD" }])
        );
        assert!(PromptCapabilities::of(&json!({ "promptCapabilities": { "image": true } })).image);
        let none = PromptCapabilities::of(&json!({ "protocolVersion": 1 }));
        assert!(!none.image);
        assert_eq!(acp_prompt("see", &[message], none), json!([{ "type": "text", "text": "see" }]));
    }
}
