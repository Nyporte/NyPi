//! The board's contract across languages (decision D123), checked by `cargo test`: the page's
//! TypeScript declarations are rendered from these types (`ts-rs`, a dev-dependency only) into
//! one checked-in file, and the golden fixture `contract/golden.json`, which the page's tests and
//! NyPi.app's check read too, must read and write back unchanged and cover every variant. A file
//! that is out of date fails here; `NYPI_BLESS_CONTRACT=1` writes it again.

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use ts_rs::{Config, TS, TypeVisitor};

use crate::*;

const BLESS: &str = "NYPI_BLESS_CONTRACT";
const REGENERATE: &str = "NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto";

/// The types the board's API answers and takes, and those the golden fixture holds examples of.
/// Every type they use is declared with them; `every_wire_type_is_declared` finds one left out.
macro_rules! wire_types {
    ($($ty:ident),* $(,)?) => {
        fn visit_roots(collector: &mut Collector<'_>) {
            $(collector.visit::<$ty>();)*
        }

        /// `value` read as the type named `name` and written again; None for a name not listed.
        fn round_trip(name: &str, value: &Value) -> Option<Result<Value, String>> {
            match name {
                $(stringify!($ty) => Some(
                    serde_json::from_value::<$ty>(value.clone())
                        .map_err(|e| format!("does not read: {e}"))
                        .and_then(|typed| serde_json::to_value(&typed).map_err(|e| format!("does not write: {e}"))),
                ),)*
                _ => None,
            }
        }
    };
}

wire_types! {
    // What the API answers and the live stream carries.
    Now, TaskDetail, LiveEvent, ActivityRow, ChatView, ActivationDetail, VaultView, VaultNoteText,
    TraceList, TraceDetail, BrainSummary, MemoryList, PortraitView, SelfView, ReviewView, AssetsView, SchedulesView,
    Telemetry, SettingsView, Overview, DeviceRole, MachineKind, DeviceAdmission, FleetApproval, RunnerRole, RunnerCatalog, HarnessModels, ActionResult,
    // What the page and NyPi.app send.
    Action,
    // What the fixture also holds on its own.
    InboxItem, Step, StoryStep, Tone, OriginKind, TraceSummary, ChatTurn, TurnAttachment,
    ActivationStep, SpanPayload, PlaneLive, ToolLive,
    // The facts the page has words for (decision D148): every tag of each is in the fixture.
    Plane, ToolStatus, TaskStanding, RunEnd, TurnOrigin, ActivationPriority, ActivationKind, ActivationState,
    TraceOrigin, TraceStatus, SpanKind, OutboxStatus, ScheduleTrigger, ScheduleAction, Weekday, CommandWhen,
    ModelService, ModelSlot, AppliesFrom, RunnerProblem, HarnessUnavailable, HarnessReadiness, ActivityKind, GoalTerm, BriefingKind, SpecialistKind, ApprovalDecision,
    ReviewWhy, ReviewOutcome,
    // The facts the page words in place of the service's sentences (decision D158).
    SpanLabel, Busy, Topic, ActivityWhat, AlertLevel, NoteWhat, Outcome,
    // What a cited step did, as the evidence manifest shows it (decision D159).
    EvidenceAction,
}

/// The constants the page uses as the board does.
fn constants() -> Vec<(&'static str, String)> {
    vec![
        ("OUTPUT_TAIL_BYTES", OUTPUT_TAIL_BYTES.to_string()),
        ("OUTPUT_TAIL_LINES", OUTPUT_TAIL_LINES.to_string()),
        ("TAIL_CHARS", TAIL_CHARS.to_string()),
    ]
}

struct Collector<'a> {
    cfg: &'a Config,
    seen: HashSet<TypeId>,
    /// Each declared type's name and its declaration.
    decls: BTreeMap<String, String>,
}

impl TypeVisitor for Collector<'_> {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        if !self.seen.insert(TypeId::of::<T>()) {
            return;
        }
        // A derived type has a place to be written to; `Vec`, `Option`, and the primitives do not.
        if T::output_path().is_some() {
            let docs = T::docs().map(|docs| format!("{}\n", tidy_comments(&docs).trim())).unwrap_or_default();
            let name = T::ident(self.cfg);
            let decl = format!("{docs}export {}", tidy(&T::decl(self.cfg)));
            if let Some(other) = self.decls.insert(name.clone(), decl.clone()) {
                assert_eq!(other, decl, "two wire types are both called {name} in TypeScript");
            }
        }
        T::visit_dependencies(self);
        T::visit_generics(self);
    }
}

/// Every declaration, by name.
fn declarations() -> BTreeMap<String, String> {
    // The board's integers are counts, sizes, and milliseconds, far below 2^53: plain numbers, as
    // `JSON.parse` gives them, not `bigint`.
    let cfg = Config::new().with_large_int("number");
    let mut collector = Collector { cfg: &cfg, seen: HashSet::new(), decls: BTreeMap::new() };
    visit_roots(&mut collector);
    collector.decls
}

fn declarations_file() -> String {
    let mut out = String::from(
        "// The board's wire types (crates/nypi-board-proto), generated by its contract test (decision D123).\n\
         // Do not edit: change the Rust types, then regenerate this file with\n\
         //   NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto\n\
         // JSON is camelCase. `field?: T` may be left out; `T | null` is a Rust Option sent as null.\n\
         \n",
    );
    for (name, value) in constants() {
        out.push_str(&format!("export const {name} = {value};\n"));
    }
    for decl in declarations().values() {
        out.push('\n');
        out.push_str(decl);
        out.push('\n');
    }
    out
}

// ---- Reading ts-rs's output ----------------------------------------------------------------------

/// A doc comment on one line: `/** text */`.
fn tidy_comments(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("/**") {
        let Some(end) = rest[start..].find("*/").map(|end| start + end) else { break };
        out.push_str(rest[..start].trim_end());
        if !out.is_empty() {
            out.push(' ');
        }
        let words: Vec<&str> = rest[start + 3..end]
            .lines()
            .map(|line| line.trim().trim_start_matches('*').trim())
            .filter(|line| !line.is_empty())
            .collect();
        out.push_str(&format!("/** {} */ ", words.join(" ")));
        rest = rest[end + 2..].trim_start();
    }
    out.push_str(rest);
    out
}

/// Splits `text` at `sep` where it stands outside brackets, strings, and comments.
fn split_top<'t>(text: &'t str, sep: &str) -> Vec<&'t str> {
    let bytes = text.as_bytes();
    let (mut depth, mut in_string, mut in_comment) = (0i32, false, false);
    let (mut parts, mut start, mut i) = (Vec::new(), 0, 0);
    while i < bytes.len() {
        if in_comment {
            if bytes[i..].starts_with(b"*/") {
                in_comment = false;
                i += 1;
            }
        } else if in_string {
            in_string = bytes[i] != b'"';
        } else if bytes[i..].starts_with(b"/**") {
            in_comment = true;
        } else {
            match bytes[i] {
                b'"' => in_string = true,
                b'{' | b'(' | b'<' | b'[' => depth += 1,
                b'}' | b')' | b'>' | b']' => depth -= 1,
                _ if depth == 0 && bytes[i..].starts_with(sep.as_bytes()) => {
                    parts.push(&text[start..i]);
                    i += sep.len();
                    start = i;
                    continue;
                }
                _ => {}
            }
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts
}

/// A field with its doc comment on the line above.
fn field_lines(field: &str, indent: &str) -> String {
    match field.strip_prefix("/**").and_then(|rest| rest.split_once("*/")) {
        Some((doc, rest)) => format!("{indent}/**{doc}*/\n{indent}{},\n", rest.trim()),
        None => format!("{indent}{},\n", field.trim()),
    }
}

/// `type X = …;` with a union's members and an object's fields one to a line.
fn tidy(decl: &str) -> String {
    let decl = tidy_comments(decl);
    let Some((head, body)) = decl.split_once(" = ") else { return decl };
    let body = body.trim().trim_end_matches(';');
    let union = |members: Vec<&str>, indent: &str| -> String {
        members.iter().map(|member| format!("\n{indent}| {}", member.trim())).collect()
    };
    let members = split_top(body, " | ");
    if members.len() > 1 && (body.len() > 100 || body.starts_with('{')) {
        return format!("{head} ={};", union(members, "  "));
    }
    if let Some(inner) = body.strip_prefix("{ ").and_then(|inner| inner.strip_suffix("}")) {
        let fields: String = split_top(inner.trim(), ", ")
            .into_iter()
            .filter(|field| !field.trim().trim_end_matches(',').is_empty())
            .map(|field| field_lines(field.trim().trim_end_matches(','), "  "))
            .collect();
        return format!("{head} = {{\n{fields}}};");
    }
    let parts = split_top(body, " & ");
    if parts.len() > 1 {
        let parts: Vec<String> = parts
            .into_iter()
            .map(|part| match part.strip_prefix('(').and_then(|inner| inner.strip_suffix(')')) {
                Some(inner) if split_top(inner, " | ").len() > 1 => {
                    format!("({}\n)", union(split_top(inner, " | "), "  "))
                }
                _ => part.to_string(),
            })
            .collect();
        return format!("{head} = {};", parts.join(" & "));
    }
    format!("{head} = {body};")
}

/// The tag field and the tags of a tagged union (`{ "kind": "idle" } | …`), or the members of a
/// union of strings (`"plain" | "good"`, with no tag field), from its declaration.
fn variants(decl: &str) -> Option<(Option<String>, BTreeSet<String>)> {
    // A long union is written `=` and then one member to a line, each after its `|`.
    let body = decl.split_once(" =")?.1.trim().trim_end_matches(';').trim();
    let members = body.strip_prefix('|').unwrap_or(body);
    let members: Vec<&str> = split_top(members, " | ").into_iter().map(str::trim).collect();
    if members.iter().all(|m| m.len() > 1 && m.starts_with('"') && m.ends_with('"') && !m[1..m.len() - 1].contains('"'))
    {
        return Some((None, members.iter().map(|m| m.trim_matches('"').to_string()).collect()));
    }
    let mut field = None;
    let mut tags = BTreeSet::new();
    let mut rest = decl;
    while let Some(at) = rest.find("{ \"") {
        let after = &rest[at + 3..];
        let (name, after) = after.split_once("\": \"")?;
        let (tag, after) = after.split_once('"')?;
        if field.get_or_insert_with(|| name.to_string()) != name {
            return None;
        }
        tags.insert(tag.to_string());
        rest = after;
    }
    field.map(|field| (Some(field), tags))
}

// ---- Files ---------------------------------------------------------------------------------------

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn golden_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("contract/golden.json")
}

/// Fails, saying how to regenerate, when `path` does not hold `want`; writes it under `BLESS`.
fn check_generated(relative: &str, want: &str, then: &str) {
    let path = repo().join(relative);
    if std::env::var(BLESS).is_ok_and(|v| v == "1") {
        std::fs::write(&path, want).unwrap_or_else(|e| panic!("cannot write {relative}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_default();
    if have == want {
        return;
    }
    let line = have
        .lines()
        .zip(want.lines())
        .position(|(a, b)| a != b)
        .unwrap_or(have.lines().count().min(want.lines().count()));
    let shown = |text: &str| text.lines().nth(line).unwrap_or("(end of file)").to_string();
    panic!(
        "{relative} is out of date with the Rust wire types (decision D123).\n\
         first difference, line {}:\n  checked in: {}\n  generated:  {}\n\
         Regenerate it with `{REGENERATE}`, then {then}",
        line + 1,
        shown(&have),
        shown(want),
    );
}

fn golden() -> BTreeMap<String, Vec<Value>> {
    let text = std::fs::read_to_string(golden_path()).expect("contract/golden.json");
    serde_json::from_str(&text).expect("contract/golden.json maps type names to lists of examples")
}

/// The fixture as TypeScript, each list checked by `tsc` against its declaration.
fn golden_file() -> String {
    let mut out = String::from(
        "// The board's golden contract fixture (crates/nypi-board-proto/contract/golden.json) as\n\
         // TypeScript, generated by the contract test (decision D123) so that `tsc` checks every\n\
         // example against the generated declarations. Do not edit: change golden.json, then run\n\
         //   NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto\n\
         import type * as wire from \"./generated\";\n\n\
         export const golden = {\n",
    );
    for (name, examples) in golden() {
        let json = serde_json::to_string_pretty(&examples).expect("JSON");
        let json = json.replace('\n', "\n  ");
        out.push_str(&format!("  {name}: {json} satisfies wire.{name}[],\n"));
    }
    out.push_str("};\n");
    out
}

/// Where what Rust writes differs from the fixture, one line for each JSON path.
fn differences(path: &str, fixture: &Value, written: &Value, out: &mut Vec<String>) {
    match (fixture, written) {
        (Value::Object(fixture), Value::Object(written)) => {
            for (key, value) in fixture {
                match written.get(key) {
                    Some(other) => differences(&format!("{path}.{key}"), value, other, out),
                    None => out.push(format!("{path}.{key}: in the fixture, but Rust does not write it")),
                }
            }
            for key in written.keys().filter(|key| !fixture.contains_key(*key)) {
                out.push(format!("{path}.{key}: Rust writes it, but the fixture does not have it"));
            }
        }
        (Value::Array(fixture), Value::Array(written)) if fixture.len() == written.len() => {
            for (i, (value, other)) in fixture.iter().zip(written).enumerate() {
                differences(&format!("{path}[{i}]"), value, other, out);
            }
        }
        _ if fixture != written => out.push(format!("{path}: the fixture has {fixture}, Rust writes {written}")),
        _ => {}
    }
}

// ---- Tests ---------------------------------------------------------------------------------------

#[test]
fn the_pages_declarations_match_the_wire_types() {
    check_generated(
        "crates/nypi-board-ui/src/api/generated.ts",
        &declarations_file(),
        "fix what `npm run typecheck` in crates/nypi-board-ui and scripts/check-macos-contract.sh report.",
    );
}

#[test]
fn the_fixtures_typescript_mirror_is_current() {
    check_generated(
        "crates/nypi-board-ui/src/api/golden.ts",
        &golden_file(),
        "run `npm run typecheck` in crates/nypi-board-ui.",
    );
}

#[test]
fn every_golden_example_reads_and_writes_back_unchanged() {
    let mut failures = Vec::new();
    for (name, examples) in golden() {
        for (i, example) in examples.iter().enumerate() {
            match round_trip(&name, example) {
                None => failures.push(format!("{name}: not a type the contract knows (add it to `wire_types!`)")),
                Some(Err(e)) => failures.push(format!("{name}[{i}] {e}")),
                Some(Ok(written)) => differences(&format!("{name}[{i}]"), example, &written, &mut failures),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "contract/golden.json no longer matches the wire types (decision D123). Bring the fixture to the new \
         shape, then run `{REGENERATE}`, `npm run typecheck && npm test` in crates/nypi-board-ui, and \
         scripts/check-macos-contract.sh.\n{}",
        failures.join("\n")
    );
}

#[test]
fn the_golden_fixture_covers_every_variant() {
    let golden = golden();
    let mut failures = Vec::new();
    for (name, decl) in declarations() {
        let Some((field, declared)) = variants(&decl) else {
            // A union this test cannot read would go unchecked: say so rather than pass.
            if decl.split_once(" =").is_some_and(|(_, body)| split_top(body.trim(), " | ").len() > 1) {
                failures.push(format!("{name}: a union whose variants this test cannot read"));
            }
            continue;
        };
        let Some(examples) = golden.get(&name) else {
            failures.push(format!("{name}: no examples; it has the variants {declared:?}"));
            continue;
        };
        let found: BTreeSet<String> = examples
            .iter()
            .filter_map(|example| match &field {
                Some(field) => example[field.as_str()].as_str().map(str::to_string),
                None => example.as_str().map(str::to_string),
            })
            .collect();
        if found != declared {
            let missing: Vec<_> = declared.difference(&found).collect();
            let unknown: Vec<_> = found.difference(&declared).collect();
            failures.push(format!("{name}: missing {missing:?}, unknown {unknown:?}"));
        }
    }
    // The home screen holds every kind of inbox item, as the page and NyPi.app read it there.
    let inbox_kinds: BTreeSet<String> = golden["Now"]
        .iter()
        .flat_map(|now| now["inbox"].as_array().cloned().unwrap_or_default())
        .filter_map(|item| item["kind"].as_str().map(str::to_string))
        .collect();
    let declared = variants(&declarations()["InboxItem"]).expect("InboxItem is a tagged union").1;
    if inbox_kinds != declared {
        failures.push(format!("Now: its inbox holds {inbox_kinds:?}, not every kind of {declared:?}"));
    }
    assert!(
        failures.is_empty(),
        "contract/golden.json does not cover every variant (decision D123): add an example of each.\n{}",
        failures.join("\n")
    );
}

#[test]
fn every_wire_type_is_declared() {
    let declared = declarations();
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")).expect("src") {
        let path = entry.expect("entry").path();
        let text = std::fs::read_to_string(&path).expect("source");
        for line in text.lines() {
            let item = line.strip_prefix("pub struct ").or_else(|| line.strip_prefix("pub enum "));
            if let Some(name) = item.and_then(|rest| rest.split([' ', '{', '(', '<', ';']).next())
                && !declared.contains_key(name)
            {
                missing.push(format!("{name} ({})", path.file_name().unwrap_or_default().to_string_lossy()));
            }
        }
        for line in text.lines().filter_map(|line| line.strip_prefix("pub const ")) {
            let name = line.split(':').next().unwrap_or_default();
            if !constants().iter().any(|(known, _)| *known == name) {
                missing.push(format!("const {name}"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "these wire types are not reached from `wire_types!` or `constants()` in contract.rs: {missing:?}"
    );
}

#[test]
fn ts_rs_output_is_read_as_it_is_written() {
    assert_eq!(
        tidy("type A = { a: string, \n/**\n * one\n * two\n */\nb: number | null, };"),
        "type A = {\n  a: string,\n  /** one two */\n  b: number | null,\n};"
    );
    assert_eq!(
        variants("export type T = { \"kind\": \"a\", x: { \"y\": \"z\" } } | { \"kind\": \"b\" };"),
        None,
        "a nested object with another tag is not taken for a variant"
    );
    assert_eq!(
        variants("export type T = { \"kind\": \"a\", x: string } | { \"kind\": \"b\" };"),
        Some((Some("kind".into()), BTreeSet::from(["a".into(), "b".into()])))
    );
    assert_eq!(variants("export type T = \"a\" | \"b\";"), Some((None, BTreeSet::from(["a".into(), "b".into()]))));
    assert_eq!(
        variants(&tidy(&format!(
            "type T = {};",
            ["a", "b", "c", "d", "e"].map(|t| format!("{{ \"kind\": \"{t}\", x: string, }}")).join(" | ")
        ))),
        Some((Some("kind".into()), ["a", "b", "c", "d", "e"].map(String::from).into())),
        "a union long enough to be written a member to a line"
    );
    assert_eq!(
        variants(&tidy(&format!(
            "type T = {};",
            ["planned", "running", "waiting", "blocked", "done", "failed", "cancelled", "stalled", "interrupted"]
                .map(|t| format!("\"{t}\""))
                .join(" | ")
        ))),
        Some((
            None,
            ["planned", "running", "waiting", "blocked", "done", "failed", "cancelled", "stalled", "interrupted"]
                .map(String::from)
                .into()
        )),
        "a union of strings long enough to be written a member to a line"
    );
    assert_eq!(variants("export type T = { a: string };"), None);
}
