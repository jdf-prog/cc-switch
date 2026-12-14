//! Opt-in, read-only description of what each coding CLI currently uses.
//!
//! Other local apps (a terminal that starts agents, for example) want to show
//! which provider and model a new session will get. They read one small JSON
//! file instead of the database or the client config files, so they never see
//! keys, endpoints, account identities or environment variables.
//!
//! The file exists only while the user has turned the setting on. It lists, per
//! tool: the tool id, the provider's display name, the model id, capabilities,
//! when that selection last changed, and whether a per-session override is
//! possible. Nothing else may be added here without the user agreeing to it.

use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_config::AppType;
use crate::model_capabilities::{image_input_capability_from_settings, ImageInputCapability};
use crate::provider::Provider;
use crate::store::AppState;

const SCHEMA_VERSION: u32 = 1;
const FILE_NAME: &str = "agent-metadata.json";
const MAX_ALIAS_CHARS: usize = 80;

/// The tools this file describes. Both switch a single current provider.
const TOOLS: [AppType; 2] = [AppType::Claude, AppType::Codex];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMetadataDocument {
    pub schema: u32,
    pub tools: Vec<ToolMetadata>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMetadata {
    pub tool: String,
    pub provider_alias: String,
    /// `None` when the provider leaves the model to the CLI's own default.
    pub model_id: Option<String>,
    pub capabilities: Capabilities,
    pub updated_at: String,
    /// CC Switch changes one global selection per tool. It cannot route one
    /// session differently from another, so this stays false until it can.
    pub session_override_allowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// "supported", "unsupported" or "unknown".
    pub image_input: String,
}

/// What is known about one tool before a timestamp is attached.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Selection {
    tool: String,
    provider_alias: String,
    model_id: Option<String>,
    capabilities: Capabilities,
}

pub fn export_path() -> PathBuf {
    crate::config::get_app_config_dir().join(FILE_NAME)
}

/// Rewrite the file from the current selection, or remove it when the setting
/// is off. Failures are logged: this file is a convenience for other apps and
/// must never fail a switch or a settings save.
pub fn refresh(state: &AppState) {
    let path = export_path();
    if !crate::settings::get_settings().expose_agent_metadata {
        if path.exists() {
            if let Err(error) = std::fs::remove_file(&path) {
                log::warn!("[agent-metadata] could not remove the export: {error}");
            }
        }
        return;
    }
    let selections: Vec<Selection> = TOOLS
        .iter()
        .filter_map(|app| current_selection(state, app))
        .collect();
    let previous = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<AgentMetadataDocument>(&text).ok());
    let document = build_document(selections, previous.as_ref(), Utc::now());
    if previous.as_ref() == Some(&document) {
        return;
    }
    if let Err(error) = crate::config::write_json_file_private(&path, &document) {
        log::warn!("[agent-metadata] could not write the export: {error}");
    }
}

fn current_selection(state: &AppState, app: &AppType) -> Option<Selection> {
    let id = crate::services::ProviderService::current(state, app.clone()).ok()?;
    if id.is_empty() {
        return None;
    }
    let provider = state.db.get_provider_by_id(&id, app).ok()??;
    Some(selection_for(app, &provider))
}

fn selection_for(app: &AppType, provider: &Provider) -> Selection {
    let model_id = model_id(app, &provider.settings_config);
    let image_input = match &model_id {
        Some(model) => {
            match image_input_capability_from_settings(&provider.settings_config, model, true) {
                ImageInputCapability::Supported => "supported",
                ImageInputCapability::Unsupported => "unsupported",
                ImageInputCapability::Unknown => "unknown",
            }
        }
        None => "unknown",
    };
    Selection {
        tool: app.as_str().to_string(),
        provider_alias: display_alias(&provider.name),
        model_id,
        capabilities: Capabilities {
            image_input: image_input.to_string(),
        },
    }
}

/// The model a provider card pins, read from the same place the client would.
fn model_id(app: &AppType, settings: &Value) -> Option<String> {
    let found = match app {
        AppType::Codex => settings
            .get("config")
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<toml::Value>().ok())
            .and_then(|doc| {
                doc.get("model")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            }),
        _ => settings
            .get("env")
            .and_then(|env| env.get("ANTHROPIC_MODEL"))
            .or_else(|| settings.get("model"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }?;
    let trimmed = found.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// A provider card's name as other apps may show it. Cards for signed-in
/// accounts are often named after the account, so anything that looks like an
/// email address is dropped rather than exported.
fn display_alias(name: &str) -> String {
    let is_break = |c: char| c.is_whitespace() || "()[]<>,;".contains(c);
    let mut alias = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, alias: &mut String| {
        if word.contains('@') {
            alias.push('…');
        } else {
            alias.push_str(word);
        }
        word.clear();
    };
    for c in name.trim().chars() {
        if is_break(c) {
            flush(&mut word, &mut alias);
            alias.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut alias);
    alias.chars().take(MAX_ALIAS_CHARS).collect()
}

/// Attach timestamps: a tool keeps its earlier time while its selection is
/// unchanged, so `updated_at` says when the selection changed, not when the
/// file was last written.
fn build_document(
    selections: Vec<Selection>,
    previous: Option<&AgentMetadataDocument>,
    now: DateTime<Utc>,
) -> AgentMetadataDocument {
    let now = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let tools = selections
        .into_iter()
        .map(|selection| {
            let unchanged = previous
                .and_then(|doc| doc.tools.iter().find(|tool| tool.tool == selection.tool))
                .filter(|tool| {
                    tool.provider_alias == selection.provider_alias
                        && tool.model_id == selection.model_id
                        && tool.capabilities == selection.capabilities
                });
            ToolMetadata {
                updated_at: unchanged
                    .map(|tool| tool.updated_at.clone())
                    .unwrap_or_else(|| now.clone()),
                tool: selection.tool,
                provider_alias: selection.provider_alias,
                model_id: selection.model_id,
                capabilities: selection.capabilities,
                session_override_allowed: false,
            }
        })
        .collect();
    AgentMetadataDocument {
        schema: SCHEMA_VERSION,
        tools,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    fn provider(name: &str, settings: Value) -> Provider {
        serde_json::from_value(json!({
            "id": "p1",
            "name": name,
            "settingsConfig": settings,
            "websiteUrl": "https://relay.example.test/console",
            "notes": "billing contact: owner@example.test"
        }))
        .expect("provider")
    }

    fn at(hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 14, hour, 0, 0).unwrap()
    }

    #[test]
    fn the_export_carries_only_the_agreed_fields() {
        let claude = provider(
            "Relay A",
            json!({
                "env": {
                    "ANTHROPIC_MODEL": "claude-sonnet-5-5",
                    "ANTHROPIC_AUTH_TOKEN": "sk-secret-value",
                    "ANTHROPIC_BASE_URL": "https://relay.example.test/v1"
                }
            }),
        );
        let document = build_document(vec![selection_for(&AppType::Claude, &claude)], None, at(9));
        let exported = serde_json::to_value(&document).unwrap();

        assert_eq!(
            exported,
            json!({
                "schema": 1,
                "tools": [{
                    "tool": "claude",
                    "provider_alias": "Relay A",
                    "model_id": "claude-sonnet-5-5",
                    "capabilities": { "image_input": "unknown" },
                    "updated_at": "2026-12-14T09:00:00Z",
                    "session_override_allowed": false
                }]
            })
        );
        let text = exported.to_string();
        for private in [
            "sk-secret-value",
            "relay.example.test",
            "owner@example.test",
        ] {
            assert!(!text.contains(private), "{private} must not be exported");
        }
    }

    #[test]
    fn a_codex_card_reports_the_model_from_its_config() {
        let codex = provider(
            "Team gateway",
            json!({
                "auth": { "OPENAI_API_KEY": "sk-secret-value" },
                "config": "model = \"gpt-5.5\"\nmodel_provider = \"gw\"\n\n[model_providers.gw]\nbase_url = \"https://gw.example.test/v1\"\n"
            }),
        );
        let selection = selection_for(&AppType::Codex, &codex);

        assert_eq!(selection.tool, "codex");
        assert_eq!(selection.model_id.as_deref(), Some("gpt-5.5"));
    }

    #[test]
    fn a_card_without_a_pinned_model_reports_none() {
        let official = provider("Claude Official", json!({ "env": {} }));

        let selection = selection_for(&AppType::Claude, &official);

        assert_eq!(selection.model_id, None);
        assert_eq!(selection.capabilities.image_input, "unknown");
    }

    #[test]
    fn an_account_email_in_a_card_name_is_not_exported() {
        assert_eq!(
            display_alias("Claude Max (owner@example.test)"),
            "Claude Max (…)"
        );
        assert_eq!(display_alias("owner@example.test"), "…");
        assert_eq!(display_alias("  Relay A  "), "Relay A");
    }

    #[test]
    #[serial_test::serial]
    fn the_file_exists_only_while_the_setting_is_on() {
        let _home = crate::test_support::TestHome::new();
        let state = AppState::new(std::sync::Arc::new(
            crate::database::Database::memory().unwrap(),
        ));
        let card = provider(
            "Relay A",
            json!({ "env": { "ANTHROPIC_MODEL": "m1", "ANTHROPIC_AUTH_TOKEN": "sk-secret-value" } }),
        );
        state.db.save_provider(&AppType::Claude, &card).unwrap();
        state
            .db
            .set_current_provider(&AppType::Claude, "p1")
            .unwrap();
        crate::settings::set_current_provider(&AppType::Claude, Some("p1")).unwrap();

        refresh(&state);
        assert!(!export_path().exists(), "off by default");

        let mut settings = crate::settings::get_settings();
        settings.expose_agent_metadata = true;
        crate::settings::update_settings(settings.clone()).unwrap();
        refresh(&state);
        let text = std::fs::read_to_string(export_path()).unwrap();
        let document: AgentMetadataDocument = serde_json::from_str(&text).unwrap();
        assert_eq!(document.tools.len(), 1);
        assert_eq!(document.tools[0].provider_alias, "Relay A");
        assert_eq!(document.tools[0].model_id.as_deref(), Some("m1"));
        assert!(!text.contains("sk-secret-value"));

        settings.expose_agent_metadata = false;
        crate::settings::update_settings(settings).unwrap();
        refresh(&state);
        assert!(!export_path().exists(), "turning it off removes the file");
    }

    #[test]
    fn updated_at_moves_only_when_the_selection_changes() {
        let first = provider("Relay A", json!({ "env": { "ANTHROPIC_MODEL": "m1" } }));
        let before = build_document(vec![selection_for(&AppType::Claude, &first)], None, at(9));

        let same = build_document(
            vec![selection_for(&AppType::Claude, &first)],
            Some(&before),
            at(10),
        );
        assert_eq!(same, before);

        let second = provider("Relay B", json!({ "env": { "ANTHROPIC_MODEL": "m1" } }));
        let changed = build_document(
            vec![selection_for(&AppType::Claude, &second)],
            Some(&before),
            at(11),
        );
        assert_eq!(changed.tools[0].provider_alias, "Relay B");
        assert_eq!(changed.tools[0].updated_at, "2026-12-14T11:00:00Z");
    }
}
