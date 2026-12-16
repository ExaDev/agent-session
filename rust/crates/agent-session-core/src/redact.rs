//! Configurable privacy and secret redaction engine with pluggable `RedactionRule` bundles.

use agent_session_schema::{AgentSession, Error};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Compiled rule entry matching sensitive tokens, home paths, private keys, or custom bundles
/// (including `x-agent-comms-redaction-rules.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionRule {
    /// Stable rule identifier (e.g. `agent-comms.connection-code`).
    pub id: String,
    /// Human-readable description of the sensitive artifact class.
    pub description: String,
    /// Regular expression pattern matched across string leaves.
    pub pattern: String,
    /// Replacement placeholder substituted for matched substrings.
    pub replacement: String,
    /// Optional metadata listing canonical fields targeted by this bundle rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_fields: Option<Vec<String>>,
}

/// Collection wrapper compatible with external extension rule bundles
/// (such as `schemas/x-agent-comms-redaction-rules.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionPatternBundle {
    /// Source extension/bundle identifier or version tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Ordered list of regex redaction rules.
    pub rules: Vec<RedactionRule>,
}

/// Either a structured bundle object or a flat JSON array of [`RedactionRule`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum BundleInput {
    Bundle(RedactionPatternBundle),
    RulesArray(Vec<RedactionRule>),
}

/// Configures which redaction transformations are active during [`Redactor::redact_session`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct RedactOptions {
    /// Scrub API keys, tokens, PEM private keys, and pluggable bundle patterns.
    pub redact_secrets: bool,
    /// Normalize `/home/<user>` and `/Users/<user>` segments to `/home/<redacted>`.
    pub redact_home_paths: bool,
    /// Strip cryptographic reasoning `signature`, `encrypted_content`, and `raw_thinking` blocks.
    pub strip_crypto_reasoning: bool,
    /// Clear verbatim `origin.raw` and `origin.raw_protobuf_b64` carrier payloads for safe sharing.
    pub strip_raw_origins: bool,
}

impl Default for RedactOptions {
    fn default() -> Self {
        Self {
            redact_secrets: true,
            redact_home_paths: true,
            strip_crypto_reasoning: true,
            strip_raw_origins: false,
        }
    }
}

/// Counters summarizing every sensitive pattern scrubbed during redaction.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RedactionSummary {
    /// Total regex substitutions applied across string fields.
    pub pattern_replacements: usize,
    /// Number of cryptographic reasoning payloads removed.
    pub crypto_reasoning_stripped: usize,
    /// Number of `origin.raw` / `origin.raw_protobuf_b64` fields cleared.
    pub raw_origins_stripped: usize,
    /// IDs of rules that matched at least once.
    pub matched_rule_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct CompiledRule {
    id: String,
    regex: Regex,
    replacement: String,
}

/// Pluggable sanitizer scrubbing secrets, paths, and cryptographic blocks cleanly.
#[derive(Debug, Clone)]
pub struct Redactor {
    rules: Vec<CompiledRule>,
    home_path_regex: Option<Regex>,
}

impl Default for Redactor {
    fn default() -> Self {
        Self::with_builtin_rules()
    }
}

impl Redactor {
    /// Creates an empty [`Redactor`] with only optional home-path sanitizer and zero secret patterns.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            rules: Vec::new(),
            home_path_regex: Regex::new(r"(?:/home/|/Users/|C:\\Users\\)[A-Za-z0-9._-]+").ok(),
        }
    }

    /// Creates a [`Redactor`] preloaded with built-in API-key, bearer-token, and PEM private-key rules.
    #[must_use]
    pub fn with_builtin_rules() -> Self {
        let mut r = Self::empty();
        let builtins = [
            RedactionRule {
                id: "builtin.openai-key".to_owned(),
                description: "OpenAI/Anthropic style sk- API keys".to_owned(),
                pattern: r"\bsk-(?:proj-|ant-[a-z0-9]+-)?[A-Za-z0-9_-]{16,}\b".to_owned(),
                replacement: "[REDACTED:API_KEY]".to_owned(),
                target_fields: None,
            },
            RedactionRule {
                id: "builtin.github-token".to_owned(),
                description: "GitHub personal access and app tokens".to_owned(),
                pattern: r"\bgh[pousr]_[A-Za-z0-9]{20,}\b".to_owned(),
                replacement: "[REDACTED:GH_TOKEN]".to_owned(),
                target_fields: None,
            },
            RedactionRule {
                id: "builtin.google-api-key".to_owned(),
                description: "Google AI / Cloud API keys".to_owned(),
                pattern: r"\bAIza[0-9A-Za-z_-]{35}\b".to_owned(),
                replacement: "[REDACTED:GOOGLE_KEY]".to_owned(),
                target_fields: None,
            },
            RedactionRule {
                id: "builtin.pem-private-key".to_owned(),
                description: "PEM encoded private key blocks".to_owned(),
                pattern: r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----".to_owned(),
                replacement: "[REDACTED:PRIVATE_KEY]".to_owned(),
                target_fields: None,
            },
        ];
        for rule in builtins {
            let _ = r.add_rule(&rule);
        }
        r
    }

    /// Registers an additional compiled [`RedactionRule`] onto this sanitizer.
    pub fn add_rule(&mut self, rule: &RedactionRule) -> Result<(), Error> {
        let regex = Regex::new(&rule.pattern).map_err(|err| {
            Error::validation(
                "INVALID_REDACTION_RULE_REGEX",
                format!(
                    "redaction rule '{}' regex failed compilation: {err}",
                    rule.id
                ),
            )
        })?;
        self.rules.push(CompiledRule {
            id: rule.id.clone(),
            regex,
            replacement: rule.replacement.clone(),
        });
        Ok(())
    }

    /// Loads all rules from a JSON [`RedactionPatternBundle`].
    pub fn add_bundle(&mut self, bundle: &RedactionPatternBundle) -> Result<(), Error> {
        for rule in &bundle.rules {
            self.add_rule(rule)?;
        }
        Ok(())
    }

    /// Parses and adds rules directly from JSON bundle text (accepting both `{ "rules": [...] }`
    /// and a bare JSON array such as `x-agent-comms-redaction-rules.json`).
    pub fn add_bundle_json(&mut self, json_str: &str) -> Result<(), Error> {
        let input: BundleInput = serde_json::from_str(json_str).map_err(|err| {
            Error::codec(
                "INVALID_REDACTION_BUNDLE",
                format!("invalid redaction bundle JSON: {err}"),
            )
        })?;
        match input {
            BundleInput::Bundle(bundle) => self.add_bundle(&bundle),
            BundleInput::RulesArray(rules) => {
                for rule in &rules {
                    self.add_rule(rule)?;
                }
                Ok(())
            }
        }
    }

    /// Applies redaction to a cloned [`AgentSession`], preserving structural validity and returning summary counts.
    pub fn redact_session(
        &self,
        session: &AgentSession,
        options: &RedactOptions,
    ) -> Result<(AgentSession, RedactionSummary), Error> {
        let mut val = serde_json::to_value(session).map_err(|err| {
            Error::codec(
                "REDACT_SERIALIZE_ERROR",
                format!("failed serializing session: {err}"),
            )
        })?;
        let mut summary = RedactionSummary::default();

        self.redact_value_recursive(&mut val, options, &mut summary);

        let sanitized: AgentSession = serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "REDACT_RESULT_INVALID",
                format!("redacted document invalid: {err}"),
            )
        })?;
        Ok((sanitized, summary))
    }

    fn redact_string(
        &self,
        s: &mut String,
        options: &RedactOptions,
        summary: &mut RedactionSummary,
    ) {
        if options.redact_secrets {
            for rule in &self.rules {
                if rule.regex.is_match(s) {
                    let count = rule.regex.find_iter(s).count();
                    let updated = rule
                        .regex
                        .replace_all(s, rule.replacement.as_str())
                        .into_owned();
                    *s = updated;
                    summary.pattern_replacements += count;
                    if !summary.matched_rule_ids.iter().any(|id| id == &rule.id) {
                        summary.matched_rule_ids.push(rule.id.clone());
                    }
                }
            }
        }
        if options.redact_home_paths
            && let Some(re) = &self.home_path_regex
            && re.is_match(s)
        {
            let count = re.find_iter(s).count();
            *s = re.replace_all(s, "/home/<redacted>").into_owned();
            summary.pattern_replacements += count;
        }
    }

    fn redact_value_recursive(
        &self,
        value: &mut Value,
        options: &RedactOptions,
        summary: &mut RedactionSummary,
    ) {
        match value {
            Value::String(s) => self.redact_string(s, options, summary),
            Value::Array(items) => {
                for item in items {
                    self.redact_value_recursive(item, options, summary);
                }
            }
            Value::Object(map) => {
                if options.strip_crypto_reasoning
                    && map.get("type").and_then(Value::as_str) == Some("reasoning")
                {
                    let mut stripped = false;
                    for key in ["signature", "encrypted_content", "raw_thinking"] {
                        if map.remove(key).is_some() {
                            stripped = true;
                        }
                    }
                    if stripped {
                        map.insert("redacted".to_owned(), Value::Bool(true));
                        summary.crypto_reasoning_stripped += 1;
                    }
                }
                if options.strip_raw_origins && map.contains_key("harness") {
                    if map.remove("raw").is_some() {
                        summary.raw_origins_stripped += 1;
                    }
                    if map.remove("raw_protobuf_b64").is_some() {
                        summary.raw_origins_stripped += 1;
                    }
                    if let Some(Value::Object(extra)) = map.get_mut("extra_fields") {
                        if extra.remove("raw_line").is_some() {
                            summary.raw_origins_stripped += 1;
                        }
                        if extra.is_empty() {
                            map.remove("extra_fields");
                        }
                    }
                }
                if options.strip_raw_origins {
                    for raw_key in [
                        "exact_main_lines",
                        "raw_line_archive",
                        "raw_summary_protobuf_b64",
                    ] {
                        if map.remove(raw_key).is_some() {
                            summary.raw_origins_stripped += 1;
                        }
                    }
                }
                for val in map.values_mut() {
                    self.redact_value_recursive(val, options, summary);
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
    }
}
