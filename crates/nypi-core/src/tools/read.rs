//! `read`: text files with offset/limit and head truncation; images as attachments. Only regular
//! files, and never whole in memory: a text file of any size is read through, keeping the lines
//! asked for (decision D133).

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail};
use async_trait::async_trait;
use base64::Engine;
use nypi_agent::{Tool, ToolContext, ToolOutput};
use nypi_ai::{ContentBlock, ToolDefinition};
use serde_json::{Value, json};

use super::files::{open_regular, read_up_to};
use super::truncate::{DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, format_size};
use super::{readable, resolve_read_path};
use crate::protected::Protected;
use tokio_util::sync::CancellationToken;

/// The largest image attached: as base64 it stays well under what a link to a device carries
/// (`nypi_node::link::MAX_LINE`), and no provider takes a larger one.
const MAX_IMAGE: usize = 10 << 20;
/// Past the lines asked for, a file is read on to count its lines up to here.
const MAX_COUNTED: u64 = 1 << 30;

pub struct ReadTool {
    pub cwd: PathBuf,
    pub protected: Arc<Protected>,
}

#[async_trait]
impl Tool for ReadTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "read".into(),
            description: format!(
                "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
                DEFAULT_MAX_BYTES / 1024
            ),
            parameters: json!({
                "type": "object",
                "required": ["path"],
                "properties": {
                    "path": { "type": "string", "description": "Path to the file to read (relative or absolute)" },
                    "offset": { "type": "integer", "description": "Line number to start reading from (1-indexed)" },
                    "limit": { "type": "integer", "description": "Maximum number of lines to read" }
                }
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: ToolContext) -> anyhow::Result<ToolOutput> {
        let raw_path = args["path"].as_str().unwrap_or_default().to_string();
        let path = resolve_read_path(&self.cwd, &raw_path);
        let real = readable(&self.protected, &path)?;
        let offset = args["offset"].as_u64().unwrap_or(1).max(1);
        let limit = args["limit"].as_u64();
        // Stopped with the call, and when it is given up on: a large file takes a while.
        let cancel = ctx.cancel.child_token();
        let _stop = cancel.clone().drop_guard();
        tokio::task::spawn_blocking(move || read(&raw_path, &path, &real, offset, limit, &cancel)).await?
    }
}

fn read(
    raw_path: &str,
    path: &Path,
    real: &Path,
    offset: u64,
    limit: Option<u64>,
    cancel: &CancellationToken,
) -> anyhow::Result<ToolOutput> {
    let cannot_read = || format!("Cannot read {}", path.display());
    let (mut file, _) = open_regular(real).with_context(cannot_read)?;
    if let Some(mime_type) = image_mime(path) {
        let Some(bytes) = read_up_to(&mut file, MAX_IMAGE).with_context(cannot_read)? else {
            bail!(
                "{} is larger than {}, the largest image that can be attached. Make a smaller copy with bash first.",
                path.display(),
                format_size(MAX_IMAGE)
            );
        };
        let data = base64::engine::general_purpose::STANDARD.encode(&bytes);
        return Ok(ToolOutput {
            content: vec![
                ContentBlock::text(format!("Read image file [{mime_type}] ({})", format_size(bytes.len()))),
                ContentBlock::Image { data, mime_type: mime_type.into() },
            ],
            ..Default::default()
        });
    }
    let mut head = Vec::new();
    (&mut file).take(8192).read_to_end(&mut head).with_context(cannot_read)?;
    if head.contains(&0) {
        bail!("{} appears to be a binary file", path.display());
    }
    file.rewind().with_context(cannot_read)?;

    let page = read_page(file, offset, limit, MAX_COUNTED, cancel).with_context(cannot_read)?;
    if cancel.is_cancelled() {
        bail!("Operation aborted");
    }
    let Page { text: mut output, kept, cut, total, counted } = page;
    // Not counted to its end, the file has at least this many lines.
    let of_total = if counted { total.to_string() } else { format!("more than {total}") };
    if offset > total {
        bail!("Offset {offset} is beyond end of file ({total} lines total)");
    }
    let last = offset - 1 + kept;
    if kept == 0 && cut {
        output = format!(
            "[Line {offset} exceeds the {} limit. Use bash: sed -n '{offset}p' {raw_path} | head -c {DEFAULT_MAX_BYTES}]",
            format_size(DEFAULT_MAX_BYTES)
        );
    } else if cut {
        output.push_str(&format!(
            "\n\n[Showing lines {offset}-{last} of {of_total}. Use offset={} to continue.]",
            last + 1
        ));
    } else if last < total {
        let more = if counted { (total - last).to_string() } else { format!("More than {}", total - last) };
        output.push_str(&format!("\n\n[{more} more lines in file. Use offset={} to continue.]", last + 1));
    }
    Ok(ToolOutput::text(output).with_details(json!({ "path": path, "totalLines": total })))
}

/// The lines of a file that were asked for, as far as they fit what is shown.
#[derive(Debug)]
struct Page {
    text: String,
    /// Lines in `text`.
    kept: u64,
    /// More lines were asked for (and are there) than fit.
    cut: bool,
    /// Lines in the file, a last newline starting one more as Pi counts them; when not `counted`,
    /// the lines passed before counting stopped.
    total: u64,
    counted: bool,
}

/// Read `file` from its start, keeping up to `limit` lines from line `offset` on within the limits
/// of what is shown, and counting the rest up to `max_counted` bytes. Of one line no more is held
/// than could be shown.
fn read_page(
    file: File,
    offset: u64,
    limit: Option<u64>,
    max_counted: u64,
    cancel: &CancellationToken,
) -> std::io::Result<Page> {
    let mut reader = BufReader::with_capacity(256 << 10, file);
    let mut page = Page { text: String::new(), kept: 0, cut: false, total: 1, counted: true };
    let past = limit.map_or(u64::MAX, |limit| (offset - 1).saturating_add(limit));
    let mut line: Vec<u8> = Vec::new();
    let mut passed = 0u64;
    while !cancel.is_cancelled() {
        let wanted = |page: &Page| page.total >= offset && page.total <= past && !page.cut;
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            if wanted(&page) {
                keep(&mut page, &line);
            }
            return Ok(page);
        }
        if passed >= max_counted && page.total >= offset && !wanted(&page) {
            page.counted = false;
            return Ok(page);
        }
        for piece in chunk.split_inclusive(|byte| *byte == b'\n') {
            let ended = piece.last() == Some(&b'\n');
            if wanted(&page) {
                // One byte over what is shown is enough to know that the line does not fit.
                let room = (DEFAULT_MAX_BYTES + 1).saturating_sub(line.len());
                let body = &piece[..piece.len() - usize::from(ended)];
                line.extend_from_slice(&body[..body.len().min(room)]);
                if ended || line.len() > DEFAULT_MAX_BYTES {
                    keep(&mut page, &line);
                    line.clear();
                }
            }
            if ended {
                page.total += 1;
            }
        }
        let taken = chunk.len();
        passed += taken as u64;
        reader.consume(taken);
    }
    Ok(page)
}

/// Add a whole line to the page, or cut the page before it when it does not fit.
fn keep(page: &mut Page, line: &[u8]) {
    let line = String::from_utf8_lossy(line);
    let extra = line.len() + usize::from(page.kept > 0);
    if page.kept >= DEFAULT_MAX_LINES as u64 || page.text.len() + extra > DEFAULT_MAX_BYTES {
        page.cut = true;
        return;
    }
    if page.kept > 0 {
        page.text.push('\n');
    }
    page.text.push_str(&line);
    page.kept += 1;
}

fn image_mime(path: &std::path::Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::truncate::truncate_head;

    /// The tool without a guard, at `dir`.
    async fn read_tool(dir: &Path, args: Value) -> anyhow::Result<ToolOutput> {
        let home = dir.join(".nypi");
        let protected = Arc::new(Protected::from_parts(&home, None, Vec::new(), Vec::new()));
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ToolContext::new("c".into(), "read".into(), CancellationToken::new(), tx);
        let reading = ReadTool { cwd: dir.to_path_buf(), protected };
        tokio::time::timeout(std::time::Duration::from_secs(20), reading.execute(args, ctx)).await.expect("never waits")
    }

    fn text(output: &ToolOutput) -> &str {
        let Some(ContentBlock::Text { text, .. }) = output.content.first() else { panic!("text") };
        text
    }

    /// Every page is what reading the file whole and cutting it gave.
    #[test]
    fn a_page_read_through_is_the_page_of_the_whole_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let long = "y".repeat(DEFAULT_MAX_BYTES + 5);
        let many = (0..2_500).map(|n| format!("{n}\n")).collect::<String>();
        let wide = format!("{}\n", "z".repeat(1_000)).repeat(80);
        let exact = format!("{}\n{}", "a".repeat(DEFAULT_MAX_BYTES - 2), "b");
        for whole in ["", "\n", "one", "one\n", "a\nb\n\nc", "caf\u{e9}\r\nb\n", &long, &many, &wide, &exact] {
            std::fs::write(&path, whole).unwrap();
            let lines: Vec<&str> = whole.split('\n').collect();
            for offset in [1, 2, 3, 2_100] {
                for limit in [None, Some(0), Some(1), Some(2), Some(2_000), Some(u64::MAX)] {
                    let file = File::open(&path).unwrap();
                    let page = read_page(file, offset, limit, u64::MAX, &CancellationToken::new()).unwrap();
                    assert_eq!(page.total, lines.len() as u64);
                    let start = offset as usize - 1;
                    if start >= lines.len() || limit == Some(0) {
                        assert_eq!((page.kept, page.cut), (0, false));
                        continue;
                    }
                    let end = limit.map_or(lines.len(), |l| start.saturating_add(l as usize).min(lines.len()));
                    let expected = truncate_head(&lines[start..end].join("\n"), DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
                    assert!(page.text == expected.text, "offset {offset}, limit {limit:?}");
                    assert_eq!((page.kept, page.cut), (expected.kept_lines as u64, expected.truncated));
                }
            }
        }
    }

    #[test]
    fn a_huge_file_is_counted_only_so_far() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        std::fs::write(&path, "0123456789\n".repeat(200_000)).unwrap();
        let page = |offset| {
            read_page(File::open(&path).unwrap(), offset, Some(1), 1 << 20, &CancellationToken::new()).unwrap()
        };
        let first = page(1);
        assert!(!first.counted && first.total < 200_000 && first.text == "0123456789");
        // Lines past where counting stops are still reached.
        assert_eq!((page(199_999).kept, page(200_001).total), (1, 200_001));
    }

    #[tokio::test]
    async fn special_files_and_oversized_images_are_errors_not_hangs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("mkfifo").arg(dir.path().join("pipe")).status().unwrap().success());
        for special in ["/dev/zero", "pipe"] {
            let error = read_tool(dir.path(), json!({ "path": special })).await.unwrap_err();
            assert!(format!("{error:#}").contains("not a regular file"), "{error:#}");
        }
        let image = File::create(dir.path().join("photo.png")).unwrap();
        image.set_len(25 << 20).unwrap();
        let error = read_tool(dir.path(), json!({ "path": "photo.png" })).await.unwrap_err();
        assert!(error.to_string().contains("larger than 10.0MB"), "{error}");
        image.set_len(MAX_IMAGE as u64).unwrap();
        let read = read_tool(dir.path(), json!({ "path": "photo.png" })).await.unwrap();
        let Some(ContentBlock::Image { data, .. }) = read.content.get(1) else { panic!("an image") };
        assert!(data.len() < nypi_node::link::MAX_LINE / 2, "far from the longest line of a link");
    }

    #[tokio::test]
    async fn what_is_left_of_a_file_is_said_as_before() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("f"), "a\nb\nc").unwrap();
        let read = read_tool(dir.path(), json!({ "path": "f", "limit": 1 })).await.unwrap();
        assert_eq!(text(&read), "a\n\n[2 more lines in file. Use offset=2 to continue.]");
        let read = read_tool(dir.path(), json!({ "path": "f", "offset": 3 })).await.unwrap();
        assert_eq!(text(&read), "c");
        let error = read_tool(dir.path(), json!({ "path": "f", "offset": 4 })).await.unwrap_err();
        assert!(error.to_string().contains("beyond end of file (3 lines total)"));
    }
}
