//! Model metadata: the built-in catalog (generated from Pi's catalog by
//! `scripts/nypi-gen-models.py`) plus user-defined models.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::stamp::{Stamp, path_key, stamp_of};
use crate::types::Usage;

/// Wire protocol a model is served through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Api {
    #[serde(rename = "anthropic-messages")]
    AnthropicMessages,
    #[serde(rename = "openai-completions")]
    OpenAiCompletions,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
    #[serde(rename = "google-generative-ai")]
    GoogleGenerativeAi,
    #[serde(rename = "bedrock-converse-stream")]
    BedrockConverseStream,
    /// Scripted responses for tests.
    #[serde(rename = "faux")]
    Faux,
}

impl Api {
    pub fn as_str(self) -> &'static str {
        match self {
            Api::AnthropicMessages => "anthropic-messages",
            Api::OpenAiCompletions => "openai-completions",
            Api::OpenAiResponses => "openai-responses",
            Api::GoogleGenerativeAi => "google-generative-ai",
            Api::BedrockConverseStream => "bedrock-converse-stream",
            Api::Faux => "faux",
        }
    }
}

/// Requested reasoning effort.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [ThinkingLevel; 7] = [
        ThinkingLevel::Off,
        ThinkingLevel::Minimal,
        ThinkingLevel::Low,
        ThinkingLevel::Medium,
        ThinkingLevel::High,
        ThinkingLevel::Xhigh,
        ThinkingLevel::Max,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ThinkingLevel::Off => "off",
            ThinkingLevel::Minimal => "minimal",
            ThinkingLevel::Low => "low",
            ThinkingLevel::Medium => "medium",
            ThinkingLevel::High => "high",
            ThinkingLevel::Xhigh => "xhigh",
            ThinkingLevel::Max => "max",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == text)
    }

    /// The thinking budget for a model that takes one in tokens rather than an effort level:
    /// Pi's `DEFAULT_THINKING_BUDGETS`, one table for Anthropic and Bedrock alike (decision
    /// D126); `xhigh` and `max` take `high`'s.
    pub fn budget_tokens(self) -> u64 {
        match self {
            ThinkingLevel::Off | ThinkingLevel::Minimal => 1024,
            ThinkingLevel::Low => 2048,
            ThinkingLevel::Medium => 8192,
            ThinkingLevel::High | ThinkingLevel::Xhigh | ThinkingLevel::Max => 16384,
        }
    }
}

/// Tokens always left for the answer when a thinking budget shares the response's ceiling.
pub const MIN_ANSWER_TOKENS: u64 = 1024;

/// Price per million tokens, in USD.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    pub input: f64,
    pub output: f64,
    #[serde(default)]
    pub cache_read: f64,
    #[serde(default)]
    pub cache_write: f64,
}

/// Per-model wire quirks. Names follow Pi's `compat` fields.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compat {
    /// Anthropic: use `thinking: {type: "adaptive"}` + `output_config.effort` instead of a token budget.
    #[serde(default)]
    pub force_adaptive_thinking: bool,
    #[serde(default)]
    pub supports_temperature: Option<bool>,
    /// OpenAI-compatible: how reasoning is requested (`openai`, `openrouter`, `deepseek`, `qwen`, `zai`, `together`, ...).
    #[serde(default)]
    pub thinking_format: Option<String>,
    /// OpenAI-compatible: `max_tokens` or `max_completion_tokens`.
    #[serde(default)]
    pub max_tokens_field: Option<String>,
    #[serde(default)]
    pub supports_developer_role: bool,
    #[serde(default)]
    pub supports_reasoning_effort: bool,
    #[serde(default)]
    pub requires_reasoning_content_on_assistant_messages: bool,
    #[serde(default)]
    pub supports_usage_in_streaming: Option<bool>,
    /// The model accepts system (or developer) messages after the conversation started, so a
    /// prompt change can be appended instead of rewriting the cached head (decision D40). Off
    /// unless verified; then later system messages are folded into the leading one.
    #[serde(default)]
    pub supports_mid_convo_system_messages: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Model {
    pub id: String,
    pub name: String,
    pub api: Api,
    pub provider: String,
    pub base_url: String,
    #[serde(default)]
    pub reasoning: bool,
    /// Accepted input kinds: "text", "image".
    #[serde(default = "default_input")]
    pub input: Vec<String>,
    #[serde(default)]
    pub cost: ModelCost,
    pub context_window: u64,
    pub max_tokens: u64,
    /// Provider-native effort per level; `null` means the level is unsupported.
    #[serde(default)]
    pub thinking_level_map: BTreeMap<String, Option<String>>,
    #[serde(default)]
    pub compat: Compat,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Environment variable holding this model's API key, overriding the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
}

fn default_input() -> Vec<String> {
    vec!["text".to_string()]
}

impl Model {
    pub fn supports_images(&self) -> bool {
        self.input.iter().any(|kind| kind == "image")
    }

    /// `provider/id`, the canonical model reference.
    pub fn reference(&self) -> String {
        format!("{}/{}", self.provider, self.id)
    }

    /// The thinking levels this model accepts (Pi's `getSupportedThinkingLevels`): only off
    /// without reasoning; a level the catalog maps to null is unsupported, and `xhigh` and `max`
    /// need a mapping of their own.
    pub fn supported_thinking_levels(&self) -> Vec<ThinkingLevel> {
        if !self.reasoning {
            return vec![ThinkingLevel::Off];
        }
        ThinkingLevel::ALL
            .into_iter()
            .filter(|level| match self.thinking_level_map.get(level.as_str()) {
                Some(None) => false,
                mapped => !matches!(level, ThinkingLevel::Xhigh | ThinkingLevel::Max) || mapped.is_some(),
            })
            .collect()
    }

    /// `level` if this model accepts it, else the nearest level it does: higher first, then
    /// lower (Pi's `clampThinkingLevel`).
    pub fn clamp_thinking(&self, level: ThinkingLevel) -> ThinkingLevel {
        let supported = self.supported_thinking_levels();
        let higher = ThinkingLevel::ALL.into_iter().filter(|l| *l >= level);
        let lower = ThinkingLevel::ALL.into_iter().rev().filter(|l| *l < level);
        higher.chain(lower).find(|l| supported.contains(l)).unwrap_or(ThinkingLevel::Off)
    }

    /// Provider-native effort string for `level`, clamped to what the model accepts, or None
    /// when thinking should be off.
    pub fn native_effort(&self, level: ThinkingLevel) -> Option<String> {
        let level = self.clamp_thinking(level);
        if !self.reasoning || level == ThinkingLevel::Off {
            return None;
        }
        match self.thinking_level_map.get(level.as_str()) {
            Some(Some(native)) => Some(native.clone()),
            // Unsupported at this level: fall back to the nearest supported higher level, then lower.
            Some(None) => {
                let higher = ThinkingLevel::ALL.iter().filter(|l| **l > level);
                let lower = ThinkingLevel::ALL.iter().rev().filter(|l| **l < level && **l != ThinkingLevel::Off);
                higher.chain(lower).find_map(|l| self.thinking_level_map.get(l.as_str()).cloned().flatten())
            }
            None => Some(level.as_str().to_string()),
        }
    }

    /// The response's ceiling and the thinking budget inside it, for a model that takes a budget
    /// (Pi's `adjustMaxTokensForThinking`): the caller's `max_tokens` with the budget added, at
    /// most the model's own limit, or that limit when the caller named none; and the budget cut
    /// to leave `MIN_ANSWER_TOKENS` for the answer.
    pub fn room_for_thinking(&self, max_tokens: Option<u64>, level: ThinkingLevel) -> (u64, u64) {
        let budget = level.budget_tokens();
        let ceiling = match max_tokens {
            Some(base) => base.saturating_add(budget).min(self.max_tokens),
            None => self.max_tokens,
        };
        (ceiling, budget.min(ceiling.saturating_sub(MIN_ANSWER_TOKENS)))
    }

    /// False when the catalog marks "off" as unsupported (the model always reasons).
    pub fn thinking_can_be_disabled(&self) -> bool {
        !matches!(self.thinking_level_map.get("off"), Some(None))
    }

    /// Fill in `usage.cost` from this model's prices.
    pub fn apply_cost(&self, usage: &mut Usage) {
        let per = |tokens: u64, price: f64| tokens as f64 * price / 1_000_000.0;
        usage.cost.input = per(usage.input, self.cost.input);
        usage.cost.output = per(usage.output, self.cost.output);
        usage.cost.cache_read = per(usage.cache_read, self.cost.cache_read);
        usage.cost.cache_write = per(usage.cache_write, self.cost.cache_write);
        usage.cost.total = usage.cost.input + usage.cost.output + usage.cost.cache_read + usage.cost.cache_write;
    }
}

const BUILTIN_MODELS: &str = include_str!("../data/models.json");

/// A catalog merged with a user's model file: the file, its stamp, and the models.
type Loaded = (std::path::PathBuf, Stamp, std::sync::Arc<Vec<Model>>);

/// The environment variables that hold the keys of the models in `path` (a user's model file)
/// and the built-in catalog: what a program NyPi starts must not be given, beside
/// `auth::provider_env_vars` (decision D134). A file the registry refuses still names them: the
/// mistake elsewhere in it must not put a key back into every subprocess.
pub fn key_env_vars(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = match ModelRegistry::load(path) {
        Ok(registry) => registry.all().iter().filter_map(|model| model.api_key_env.clone()).collect(),
        Err(_) => {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            let models: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let named = models.as_array().into_iter().flatten().filter_map(|model| model["apiKeyEnv"].as_str());
            named.map(str::to_string).collect()
        }
    };
    names.sort();
    names.dedup();
    names
}

/// The catalogs merged with a user's model file, newest first (`ModelRegistry::load`).
static LOADED: std::sync::Mutex<Vec<Loaded>> = std::sync::Mutex::new(Vec::new());
const KEPT_CATALOGS: usize = 4;

/// A Claude model as Anthropic's own catalog names it, from however a provider names it:
/// `us.anthropic.claude-opus-4-6-v1:0` and `claude-opus-4-6-20260101` are both `claude-opus-4-6`.
fn claude_family(id: &str) -> Option<String> {
    let id = id.to_lowercase();
    let start = id.find("claude-")?;
    let mut family = id[start..].split(':').next().unwrap_or_default().to_string();
    if let Some(at) = family.rfind("-v").filter(|at| family[at + 2..].chars().all(|c| c.is_ascii_digit())) {
        family.truncate(at);
    }
    if let Some(at) =
        family.rfind('-').filter(|at| family.len() - at == 9 && family[at + 1..].chars().all(|c| c.is_ascii_digit()))
    {
        family.truncate(at);
    }
    Some(family)
}

/// Bedrock's Claude models come into Pi's catalog without the `compat` of the same model on
/// Anthropic's API, which says how it thinks (adaptive or by budget) and whether it takes a
/// temperature. Each is given that model's (decision D126), so the Bedrock adapter reads the
/// model rather than its name.
pub(crate) fn inherit_claude_compat<'a>(models: &mut [Model], catalog: impl IntoIterator<Item = &'a Model>) {
    let first_party: std::collections::HashMap<String, Compat> = catalog
        .into_iter()
        .filter(|m| m.api == Api::AnthropicMessages && m.provider == "anthropic")
        .filter_map(|m| Some((claude_family(&m.id)?, m.compat.clone())))
        .collect();
    for model in models.iter_mut().filter(|m| m.api == Api::BedrockConverseStream) {
        let Some(compat) = claude_family(&model.id).and_then(|family| first_party.get(&family)) else { continue };
        model.compat.force_adaptive_thinking |= compat.force_adaptive_thinking;
        model.compat.supports_temperature = model.compat.supports_temperature.or(compat.supports_temperature);
    }
}

/// Built-in catalog plus user models. User models with the same reference replace built-ins.
/// Clones share one catalog until one of them adds a model (decision D124): a task's runtime
/// is handed the conversation's, and reads and copies no catalog of its own.
#[derive(Clone, Debug)]
pub struct ModelRegistry {
    models: std::sync::Arc<Vec<Model>>,
}

impl ModelRegistry {
    /// Built-in catalog only.
    pub fn builtin() -> Self {
        // Parsed once for the process (decision D120): every runtime, a task's too, starts from
        // this catalog, over half a megabyte of JSON.
        static BUILTIN: std::sync::LazyLock<std::sync::Arc<Vec<Model>>> = std::sync::LazyLock::new(|| {
            let mut models: Vec<Model> =
                serde_json::from_str(BUILTIN_MODELS).expect("built-in model catalog is valid JSON");
            let catalog = models.clone();
            inherit_claude_compat(&mut models, &catalog);
            std::sync::Arc::new(models)
        });
        ModelRegistry { models: BUILTIN.clone() }
    }

    /// Built-in catalog plus the models in `path` (a JSON array of models), if it exists. The
    /// merged catalog is kept by the file's path, modification time, and size (decision D126):
    /// the board and the runtimes ask for it on every settings read, and the file seldom
    /// changes. At most `KEPT_CATALOGS` are kept, and one whose file is gone is let go.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let path = &path_key(path);
        let Some(stamp) = stamp_of(path) else { return Ok(Self::builtin()) };
        let mut kept = LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, _, models)) = kept.iter().find(|(file, seen, _)| file == path && *seen == stamp) {
            return Ok(ModelRegistry { models: models.clone() });
        }
        let mut registry = Self::builtin();
        let text = std::fs::read_to_string(path)?;
        let mut user: Vec<Model> =
            serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("invalid model file {}: {e}", path.display()))?;
        let catalog: Vec<Model> = registry.all().iter().chain(&user).cloned().collect();
        inherit_claude_compat(&mut user, &catalog);
        for model in user {
            registry.add(model);
        }
        kept.retain(|(file, _, _)| file != path && file.exists());
        kept.insert(0, (path.to_path_buf(), stamp, registry.models.clone()));
        kept.truncate(KEPT_CATALOGS);
        Ok(registry)
    }

    pub fn add(&mut self, model: Model) {
        let models = std::sync::Arc::make_mut(&mut self.models);
        models.retain(|m| !(m.provider == model.provider && m.id == model.id));
        models.push(model);
    }

    /// `add`, unless the catalog holds `model` already as it is: a catalog shared with another
    /// registry is copied only when it really changes.
    pub fn ensure(&mut self, model: Model) {
        if !self.models.contains(&model) {
            self.add(model);
        }
    }

    pub fn all(&self) -> &[Model] {
        self.models.as_slice()
    }

    /// Whether this registry and `other` read one catalog, not two copies of it.
    pub fn shares_catalog(&self, other: &ModelRegistry) -> bool {
        std::sync::Arc::ptr_eq(&self.models, &other.models)
    }

    /// Resolve `provider/id`, or a bare `id` (preferring first-party providers).
    pub fn find(&self, reference: &str) -> Option<&Model> {
        if let Some((provider, id)) = reference.split_once('/')
            && let Some(model) = self.models.iter().find(|m| m.provider == provider && m.id == id)
        {
            return Some(model);
        }
        const PREFERRED: [&str; 3] = ["anthropic", "openai", "deepseek"];
        let mut matches: Vec<&Model> = self.models.iter().filter(|m| m.id == reference).collect();
        matches.sort_by_key(|m| PREFERRED.iter().position(|p| *p == m.provider).unwrap_or(PREFERRED.len()));
        matches.into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reasoning(map: &[(&str, Option<&str>)]) -> Model {
        let mut model = crate::providers::faux::faux_model();
        model.reasoning = true;
        model.thinking_level_map = map.iter().map(|(k, v)| (k.to_string(), v.map(str::to_string))).collect();
        model
    }

    #[test]
    fn thinking_levels_follow_the_catalog_as_in_pi() {
        use ThinkingLevel::*;
        assert_eq!(crate::providers::faux::faux_model().supported_thinking_levels(), [Off]);
        let plain = reasoning(&[]);
        assert_eq!(plain.supported_thinking_levels(), [Off, Minimal, Low, Medium, High]);
        assert_eq!(plain.clamp_thinking(Max), High, "xhigh and max need a mapping");
        assert_eq!(plain.native_effort(Xhigh).as_deref(), Some("high"));

        let always_on = reasoning(&[("off", None), ("minimal", None), ("xhigh", Some("xhigh"))]);
        assert_eq!(always_on.supported_thinking_levels(), [Low, Medium, High, Xhigh]);
        assert_eq!(always_on.clamp_thinking(Off), Low, "the next higher level first");
        assert_eq!(always_on.clamp_thinking(Max), Xhigh, "then the next lower");
    }

    #[test]
    fn clones_share_one_catalog_until_one_changes() {
        let builtin = ModelRegistry::builtin();
        let mut copy = builtin.clone();
        assert!(copy.shares_catalog(&builtin) && copy.shares_catalog(&ModelRegistry::builtin()));
        let faux = crate::providers::faux::faux_model();
        copy.ensure(faux.clone());
        assert!(!copy.shares_catalog(&builtin), "adding a model copies the catalog");
        assert!(copy.find(&faux.reference()).is_some() && builtin.find(&faux.reference()).is_none());
        let again = copy.clone();
        copy.ensure(faux);
        assert!(copy.shares_catalog(&again), "a model it holds already changes nothing");
    }

    /// A Bedrock Claude model thinks and takes a temperature as the same model on Anthropic's
    /// API says (decision D126), whatever its region prefix, version, or date.
    #[test]
    fn bedrock_claude_models_take_the_anthropic_models_compat() {
        assert_eq!(claude_family("us.anthropic.claude-opus-4-6-v1:0").as_deref(), Some("claude-opus-4-6"));
        assert_eq!(claude_family("anthropic.claude-haiku-4-5-20251001-v1:0").as_deref(), Some("claude-haiku-4-5"));
        assert_eq!(claude_family("claude-sonnet-5-5").as_deref(), Some("claude-sonnet-5-5"));
        let registry = ModelRegistry::builtin();
        let bedrock = |id: &str| registry.find(&format!("amazon-bedrock/{id}")).unwrap().compat.clone();
        assert!(bedrock("global.anthropic.claude-opus-4-6-v1").force_adaptive_thinking);
        assert_eq!(bedrock("anthropic.claude-opus-5-5").supports_temperature, Some(false));
        assert!(!bedrock("global.anthropic.claude-sonnet-4-5-20250929-v1:0").force_adaptive_thinking);
    }

    /// A user's model file is merged once for each state of the file, and read again when it
    /// changes (decision D126).
    #[test]
    fn a_merged_catalog_is_kept_until_its_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.json");
        let mut faux = crate::providers::faux::faux_model();
        std::fs::write(&path, serde_json::to_string(&[&faux]).unwrap()).unwrap();
        let first = ModelRegistry::load(&path).unwrap();
        let again = ModelRegistry::load(&path).unwrap();
        assert!(first.shares_catalog(&again), "not merged twice");
        faux.id = "faux-renamed-and-longer".into();
        std::fs::write(&path, serde_json::to_string(&[&faux]).unwrap()).unwrap();
        let changed = ModelRegistry::load(&path).unwrap();
        assert!(!changed.shares_catalog(&first));
        assert!(changed.find(&faux.reference()).is_some());
        assert!(ModelRegistry::load(&dir.path().join("none.json")).unwrap().shares_catalog(&ModelRegistry::builtin()));
    }

    #[test]
    fn builtin_catalog_loads_and_resolves() {
        let registry = ModelRegistry::builtin();
        assert!(registry.all().len() > 100);
        let model = registry.find("anthropic/claude-sonnet-5-5").expect("sonnet 5.5 in catalog");
        assert_eq!(model.api, Api::AnthropicMessages);
        assert_eq!(registry.find("claude-sonnet-5-5").unwrap().provider, "anthropic");
    }

    #[test]
    fn native_effort_skips_unsupported_levels() {
        let mut model = ModelRegistry::builtin().find("anthropic/claude-sonnet-5-5").unwrap().clone();
        // The catalog marks "off" unsupported (the model always reasons), so off clamps up, as in Pi.
        assert_eq!(model.native_effort(ThinkingLevel::Off).as_deref(), Some("low"));
        assert_eq!(model.native_effort(ThinkingLevel::High).as_deref(), Some("high"));
        // "minimal" maps to null in the catalog, so the next supported level is used.
        assert_eq!(model.native_effort(ThinkingLevel::Minimal).as_deref(), Some("low"));
        model.reasoning = false;
        assert_eq!(model.native_effort(ThinkingLevel::High), None);
    }

    /// A custom model's key variable is known also when the file does not load, and by whatever
    /// path the file is named.
    #[test]
    fn the_key_variables_of_a_model_file_are_known() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        assert!(key_env_vars(&file).iter().all(|name| !name.starts_with("MY_")));
        let model = |env: &str| {
            let mut model = serde_json::to_value(crate::providers::faux::faux_model()).unwrap();
            model["id"] = env.to_lowercase().into();
            model["apiKeyEnv"] = env.into();
            model
        };
        std::fs::write(&file, serde_json::json!([model("MY_GATEWAY"), model("MY_OTHER")]).to_string()).unwrap();
        let names = key_env_vars(&dir.path().join("./gone/../models.json"));
        assert!(names.contains(&"MY_GATEWAY".to_string()) && names.contains(&"MY_OTHER".to_string()));
        std::fs::write(&file, r#"[{"apiKeyEnv":"MY_BROKEN"}]"#).unwrap();
        assert!(ModelRegistry::load(&file).is_err());
        assert_eq!(key_env_vars(&file), ["MY_BROKEN"]);
    }
}
