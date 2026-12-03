//! API key resolution: environment variables first (the process's own, then the user's env
//! files), then `~/.nypi/auth.json`.
//!
//! Env files are a home's (decision D126): `use_env_files` names the files a NyPi home reads, in
//! order, and each is read again when its modification time or size changes, so an edit takes
//! effect at the next lookup and a home never sees another's values. Their values stay in this
//! private lookup and are never exported to the process environment, so tool subprocesses
//! cannot read unrelated secrets that live in the same file (decision D8). `AuthSnapshot` reads
//! `auth.json` once (again only when it changed) and answers for many models: listing the
//! catalog reads it once, not once per model.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// The variable Pi reads each provider's key from: the one table both the lookup and the list
/// of what a subprocess must never be given are made from.
pub const PROVIDER_ENV_VARS: &[(&str, &str)] = &[
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("google", "GEMINI_API_KEY"),
    // A Bedrock API key; without one the adapter signs requests with AWS credentials.
    ("amazon-bedrock", "AWS_BEARER_TOKEN_BEDROCK"),
    ("openai", "OPENAI_API_KEY"),
    ("azure", "AZURE_OPENAI_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("openrouter", "OPENROUTER_API_KEY"),
    ("vercel-ai-gateway", "AI_GATEWAY_API_KEY"),
    ("groq", "GROQ_API_KEY"),
    ("cerebras", "CEREBRAS_API_KEY"),
    ("xai", "XAI_API_KEY"),
    ("nvidia", "NVIDIA_API_KEY"),
    ("mistral", "MISTRAL_API_KEY"),
    ("huggingface", "HF_TOKEN"),
    ("fireworks", "FIREWORKS_API_KEY"),
    ("together", "TOGETHER_API_KEY"),
    ("baseten", "BASETEN_API_KEY"),
    ("zai", "ZAI_API_KEY"),
    ("zai-coding-cn", "ZAI_CODING_CN_API_KEY"),
    ("minimax", "MINIMAX_API_KEY"),
    ("minimax-cn", "MINIMAX_CN_API_KEY"),
    ("moonshotai", "MOONSHOT_API_KEY"),
    ("moonshotai-cn", "MOONSHOT_API_KEY"),
    ("kimi-coding", "KIMI_API_KEY"),
    ("opencode", "OPENCODE_API_KEY"),
    ("opencode-go", "OPENCODE_API_KEY"),
    ("qwen-token-plan", "QWEN_TOKEN_PLAN_API_KEY"),
    ("qwen-token-plan-individual", "QWEN_TOKEN_PLAN_API_KEY"),
    ("qwen-token-plan-cn", "QWEN_TOKEN_PLAN_CN_API_KEY"),
    ("ant-ling", "ANT_LING_API_KEY"),
    ("xiaomi", "XIAOMI_API_KEY"),
    ("xiaomi-token-plan-cn", "XIAOMI_TOKEN_PLAN_CN_API_KEY"),
    ("xiaomi-token-plan-ams", "XIAOMI_TOKEN_PLAN_AMS_API_KEY"),
    ("xiaomi-token-plan-sgp", "XIAOMI_TOKEN_PLAN_SGP_API_KEY"),
];

/// The other credentials a provider reads: Bedrock signs with the AWS keys when it has no
/// bearer token.
const OTHER_PROVIDER_CREDENTIALS: &[&str] = &["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN"];

/// Environment variable Pi uses for `provider`.
pub fn env_var_for(provider: &str) -> Option<&'static str> {
    PROVIDER_ENV_VARS.iter().find(|(name, _)| *name == provider).map(|(_, var)| *var)
}

/// Every variable a provider reads its credentials from: what a program NyPi starts must never
/// be given, known without loading the model catalog (decision D111).
pub fn provider_env_vars() -> impl Iterator<Item = &'static str> {
    let mut seen = std::collections::HashSet::new();
    PROVIDER_ENV_VARS
        .iter()
        .map(|(_, var)| *var)
        .chain(OTHER_PROVIDER_CREDENTIALS.iter().copied())
        .filter(move |var| seen.insert(*var))
}

/// Whether `name` is one of `provider_env_vars`.
pub fn is_provider_env_var(name: &str) -> bool {
    PROVIDER_ENV_VARS.iter().any(|(_, var)| *var == name) || OTHER_PROVIDER_CREDENTIALS.contains(&name)
}

/// A file read for what it holds, with the modification time and size it had then.
type Stamp = (Option<SystemTime>, u64);

fn stamp_of(path: &Path) -> Option<Stamp> {
    std::fs::metadata(path).ok().map(|meta| (meta.modified().ok(), meta.len()))
}

/// One env file as last read.
struct EnvFile {
    stamp: Option<Stamp>,
    values: HashMap<String, String>,
}

impl EnvFile {
    /// Read again when it changed (or appeared, or went).
    fn refreshed(&mut self, path: &Path) {
        let stamp = stamp_of(path);
        if stamp != self.stamp {
            self.values = std::fs::read_to_string(path).map(|text| parse_env(&text)).unwrap_or_default();
            self.stamp = stamp;
        }
    }
}

/// `KEY=value` lines (an `export ` before one, quotes around a value, and `#` comments allowed).
fn parse_env(text: &str) -> HashMap<String, String> {
    let mut values = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        values.entry(key.to_string()).or_insert_with(|| value.to_string());
    }
    values
}

/// The env files of each NyPi home this process works in, in order, and which home named its
/// files last: what a lookup without a home reads.
#[derive(Default)]
struct EnvFiles {
    homes: HashMap<PathBuf, Vec<(PathBuf, EnvFile)>>,
    latest: Option<PathBuf>,
}

static ENV_FILES: Mutex<Option<EnvFiles>> = Mutex::new(None);

/// The key a home or a file is kept under: the path as it is really reached, symlinks followed,
/// so `~/.nypi` named through a link and by its target is one entry. This is the meaning of
/// `nypi_vault::home::real_path`, which every other table keyed by a path uses; `nypi-ai` sits
/// below `nypi-vault` and cannot call it, so each part that exists is resolved by the system, one
/// that does not is kept as spelled, and `..` climbs out of either (`gone/../link` is `link`).
fn path_key(path: &Path) -> PathBuf {
    let absolute = if path.is_relative() {
        std::env::current_dir().map(|dir| dir.join(path)).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    if let Ok(resolved) = std::fs::canonicalize(&absolute) {
        return resolved;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            part => {
                resolved.push(part);
                if let Ok(real) = std::fs::canonicalize(&resolved) {
                    resolved = real;
                }
            }
        }
    }
    resolved
}

fn with_env_files<R>(look: impl FnOnce(&mut EnvFiles) -> R) -> R {
    let mut table = ENV_FILES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    look(table.get_or_insert_with(EnvFiles::default))
}

/// Name the env files the NyPi home at `home` reads, in order: a value in an earlier file wins.
/// Homes that are gone from disk are let go, so a process that meets many (a test run) keeps
/// only those that exist.
pub fn use_env_files(home: &Path, files: impl IntoIterator<Item = PathBuf>) {
    let files: Vec<PathBuf> = files.into_iter().collect();
    let home = path_key(home);
    with_env_files(|table| {
        table.homes.retain(|kept, _| kept.exists());
        let kept = table.homes.entry(home.clone()).or_default();
        let same = kept.len() == files.len() && kept.iter().zip(&files).all(|((path, _), file)| path == file);
        if !same {
            *kept = files.into_iter().map(|path| (path, EnvFile { stamp: None, values: HashMap::new() })).collect();
        }
        table.latest = Some(home);
    });
}

/// A value from the env files of `home` (None: those of the home that named its files last),
/// each read again if it changed.
fn from_env_files(home: Option<&Path>, name: &str) -> Option<String> {
    let home = home.map(path_key);
    with_env_files(|table| {
        let home = home.or_else(|| table.latest.clone())?;
        let files = table.homes.get_mut(&home)?;
        files.iter_mut().find_map(|(path, file)| {
            file.refreshed(path);
            file.values.get(name).cloned()
        })
    })
}

/// A variable from the process environment, else from the env files of the home that named
/// its files last (`use_env_files`). Empty values count as unset.
pub fn lookup_env(name: &str) -> Option<String> {
    lookup_env_in(None, name)
}

/// `lookup_env`, reading the env files of the NyPi home at `home` when one is named.
pub fn lookup_env_in(home: Option<&Path>, name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| from_env_files(home, name))
        .filter(|value| !value.is_empty())
}

/// `auth.json` files as last parsed, by path. Bounded: a file gone from disk is let go, and
/// beyond `KEPT_AUTH_FILES` the table starts over.
/// One `auth.json` as last parsed: the stamp it had, and its `{ "provider": "key" }` map.
type AuthFile = (Option<Stamp>, Arc<BTreeMap<String, String>>);

static AUTH_FILES: Mutex<Option<HashMap<PathBuf, AuthFile>>> = Mutex::new(None);
const KEPT_AUTH_FILES: usize = 16;

/// The `{ "provider": "key" }` map of `auth_file`, parsed again only when it changed.
fn auth_map(auth_file: &Path) -> Arc<BTreeMap<String, String>> {
    let auth_file = &path_key(auth_file);
    let stamp = stamp_of(auth_file);
    let mut table = AUTH_FILES.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let table = table.get_or_insert_with(HashMap::new);
    if let Some((seen, map)) = table.get(auth_file)
        && *seen == stamp
    {
        return map.clone();
    }
    let map: Arc<BTreeMap<String, String>> = Arc::new(
        std::fs::read_to_string(auth_file).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default(),
    );
    table.retain(|path, _| path.exists());
    if table.len() >= KEPT_AUTH_FILES {
        table.clear();
    }
    table.insert(auth_file.to_path_buf(), (stamp, map.clone()));
    map
}

/// The keys a NyPi home can use now, read once for many lookups: the home's env files and its
/// `auth.json` (`~/.nypi/auth.json`), each as it stands (decision D126).
pub struct AuthSnapshot {
    home: Option<PathBuf>,
    auth: Arc<BTreeMap<String, String>>,
}

impl AuthSnapshot {
    /// The keys of the home whose `auth.json` is `auth_file`.
    pub fn read(auth_file: &Path) -> AuthSnapshot {
        AuthSnapshot { home: auth_file.parent().map(Path::to_path_buf), auth: auth_map(auth_file) }
    }

    fn env(&self, name: &str) -> Option<String> {
        lookup_env_in(self.home.as_deref(), name)
    }

    /// The key for `provider`: `<PROVIDER>`'s variable (Pi's name, then
    /// `NYPI_<PROVIDER>_API_KEY`), then `auth.json`. None when no key is configured.
    pub fn provider_key(&self, provider: &str) -> Option<String> {
        let generic = format!("NYPI_{}_API_KEY", provider.to_uppercase().replace('-', "_"));
        env_var_for(provider)
            .and_then(|name| self.env(name))
            .or_else(|| self.env(&generic))
            .or_else(|| self.auth.get(provider).cloned().filter(|key| !key.is_empty()))
    }

    /// The key for `model`: its own `apiKeyEnv` first, then its provider's.
    pub fn model_key(&self, model: &crate::models::Model) -> Option<String> {
        model.api_key_env.as_deref().and_then(|name| self.env(name)).or_else(|| self.provider_key(&model.provider))
    }
}

/// Resolve the key for `model`: its own `apiKeyEnv` first, then the provider lookup. To ask for
/// many models, read one `AuthSnapshot`.
pub fn resolve_model_key(model: &crate::models::Model, auth_file: &Path) -> Option<String> {
    AuthSnapshot::read(auth_file).model_key(model)
}

/// Resolve the key for `provider` (see `AuthSnapshot::provider_key`).
pub fn resolve_api_key(provider: &str, auth_file: &Path) -> Option<String> {
    AuthSnapshot::read(auth_file).provider_key(provider)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_provider_key_is_among_the_known_ones() {
        for (provider, name) in PROVIDER_ENV_VARS {
            assert_eq!(env_var_for(provider), Some(*name));
            assert!(provider_env_vars().any(|known| known == *name), "{provider}: {name}");
            assert!(is_provider_env_var(name));
        }
        // Bedrock signs with the AWS keys when it has no bearer token: they are NyPi's too.
        for name in ["AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY", "AWS_SESSION_TOKEN"] {
            assert!(provider_env_vars().any(|known| known == name), "{name}");
        }
        let all: Vec<&str> = provider_env_vars().collect();
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(all.len(), unique.len(), "each once");
    }

    /// An env file edited while the process runs is read again at the next lookup, and one home
    /// never sees another's values (decision D126).
    #[test]
    fn env_files_are_a_homes_and_follow_their_edits() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let var = "NYPI_TEST_AUTH_RELOAD_KEY";
        std::fs::write(one.path().join(".env"), format!("{var}=first\n")).unwrap();
        use_env_files(one.path(), [one.path().join(".env")]);
        use_env_files(two.path(), [two.path().join(".env")]);
        let auth = |home: &tempfile::TempDir| AuthSnapshot::read(&home.path().join("auth.json"));
        assert_eq!(auth(&one).env(var).as_deref(), Some("first"));
        assert_eq!(auth(&two).env(var), None, "another home's file is not read");

        // A different size, so the change is seen even within the clock's resolution.
        std::fs::write(one.path().join(".env"), format!("{var}=second-value\n")).unwrap();
        assert_eq!(auth(&one).env(var).as_deref(), Some("second-value"));

        std::fs::write(one.path().join("auth.json"), r#"{"nypi-test-provider":"from-auth"}"#).unwrap();
        let snapshot = auth(&one);
        assert_eq!(snapshot.provider_key("nypi-test-provider").as_deref(), Some("from-auth"));
        assert_eq!(auth(&two).provider_key("nypi-test-provider"), None);
    }

    /// A home named through a symlink and by its target is one home: its env files are found
    /// whichever way a lookup names it.
    #[cfg(unix)]
    #[test]
    fn a_home_named_through_a_link_is_the_same_home() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let var = "NYPI_TEST_AUTH_LINKED_HOME_KEY";
        std::fs::write(home.join(".env"), format!("{var}=linked\n")).unwrap();
        use_env_files(&link, [home.join(".env")]);
        assert_eq!(AuthSnapshot::read(&home.join("auth.json")).env(var).as_deref(), Some("linked"));
        assert_eq!(path_key(&link.join("missing/auth.json")), path_key(&home).join("missing/auth.json"));
        // A detour through a folder that does not exist ends at `..`, and the link is followed.
        let detour = link.parent().unwrap().join("gone/deeper/../..").join(link.file_name().unwrap());
        assert_eq!(path_key(&detour.join("missing/auth.json")), path_key(&home).join("missing/auth.json"));
    }
}
