//! Persistent coding agent settings (default agent, enable/disable guardrails,
//! per-agent default model overrides) and per-agent model discovery status types.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::model_catalog::AgentModelCatalog;
use crate::models::AgentType;

/// Integrated coding agents in canonical display order.
pub const INTEGRATED_CODING_AGENTS: [AgentType; 6] = [
    AgentType::Antigravity,
    AgentType::OpenCode,
    AgentType::Codex,
    AgentType::Cline,
    AgentType::Cursor,
    AgentType::Devin,
];

/// Returns `true` when `agent` is one of the 6 integrated coding agents.
pub fn is_integrated_coding_agent(agent: &AgentType) -> bool {
    INTEGRATED_CODING_AGENTS.contains(agent)
}

/// Errors returned when validating changes to [`CodingAgentSettings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodingAgentSettingError {
    InvalidAgent(String),
    AgentDisabled(AgentType),
    CannotDisableDefault(AgentType),
    HasActiveSessions { agent: AgentType, count: usize },
}

impl CodingAgentSettingError {
    /// Returns a stable machine-readable error code for HTTP responses.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidAgent(_) => "unsupported_agent",
            Self::AgentDisabled(_) => "agent_disabled",
            Self::CannotDisableDefault(_) => "cannot_disable_default_agent",
            Self::HasActiveSessions { .. } => "agent_has_active_sessions",
        }
    }
}

impl fmt::Display for CodingAgentSettingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidAgent(raw) => write!(
                f,
                "Agent '{raw}' is not supported; only Antigravity, OpenCode, Codex, Cline, Grok Build, and Devin are supported"
            ),
            Self::AgentDisabled(agent) => {
                write!(
                    f,
                    "Coding agent is disabled in Settings ({})",
                    agent.display_name()
                )
            }
            Self::CannotDisableDefault(agent) => write!(
                f,
                "Cannot disable the default coding agent ({}). Choose another default agent first.",
                agent.display_name()
            ),
            Self::HasActiveSessions { agent, count } => write!(
                f,
                "Cannot disable {} while {count} active run(s) are still in progress.",
                agent.display_name()
            ),
        }
    }
}

impl std::error::Error for CodingAgentSettingError {}

/// User-configured coding agent settings stored independently from discovered model caches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CodingAgentSettings {
    pub default_agent: AgentType,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_agents: Vec<AgentType>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_models: BTreeMap<String, String>,
}

impl Default for CodingAgentSettings {
    fn default() -> Self {
        Self {
            default_agent: AgentType::Antigravity,
            disabled_agents: Vec::new(),
            default_models: BTreeMap::new(),
        }
    }
}

impl CodingAgentSettings {
    /// Normalizes invariants: ensures `default_agent` is integrated, removes unknown,
    /// duplicate, or default entries from `disabled_agents`, and drops unknown/blank
    /// entries from `default_models`.
    pub fn normalize(&mut self) {
        if !is_integrated_coding_agent(&self.default_agent) {
            self.default_agent = AgentType::Antigravity;
        }

        let mut deduped = Vec::new();
        for agent in self.disabled_agents.drain(..) {
            if is_integrated_coding_agent(&agent)
                && agent != self.default_agent
                && !deduped.contains(&agent)
            {
                deduped.push(agent);
            }
        }
        self.disabled_agents = deduped;

        let mut cleaned_models = BTreeMap::new();
        for (raw_key, raw_model) in std::mem::take(&mut self.default_models) {
            let Some(parsed_agent) = AgentType::from_non_empty_str(&raw_key) else {
                continue;
            };
            if !is_integrated_coding_agent(&parsed_agent) {
                continue;
            }
            let model_id = raw_model.trim();
            if model_id.is_empty() {
                continue;
            }
            cleaned_models.insert(parsed_agent.as_str().to_string(), model_id.to_string());
        }
        self.default_models = cleaned_models;
    }

    /// Returns whether `agent` is an integrated coding agent that is currently enabled.
    pub fn is_enabled(&self, agent: &AgentType) -> bool {
        is_integrated_coding_agent(agent) && !self.disabled_agents.contains(agent)
    }

    /// Returns the configured default agent if enabled, otherwise the first enabled
    /// integrated agent (falling back to `Antigravity`).
    pub fn effective_default_agent(&self) -> AgentType {
        if self.is_enabled(&self.default_agent) {
            return self.default_agent.clone();
        }
        INTEGRATED_CODING_AGENTS
            .iter()
            .find(|agent| self.is_enabled(agent))
            .cloned()
            .unwrap_or(AgentType::Antigravity)
    }

    /// Returns the user-configured default model override for `agent`, if any.
    pub fn default_model_for(&self, agent: &AgentType) -> Option<&str> {
        if !is_integrated_coding_agent(agent) {
            return None;
        }
        self.default_models
            .get(agent.as_str())
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    /// Resolves the effective default model id for `agent`, prioritizing the user's
    /// saved override over the discovered catalog's `is_default` entry.
    pub fn resolve_effective_default_model(
        &self,
        catalog: &AgentModelCatalog,
        agent: &AgentType,
    ) -> Option<String> {
        self.default_model_for(agent)
            .map(str::to_string)
            .or_else(|| catalog.default_model_id_for(agent))
    }

    /// Sets the default coding agent after checking it is integrated and enabled.
    pub fn set_default_agent(&mut self, agent: AgentType) -> Result<(), CodingAgentSettingError> {
        if !is_integrated_coding_agent(&agent) {
            return Err(CodingAgentSettingError::InvalidAgent(
                agent.as_str().to_string(),
            ));
        }
        if !self.is_enabled(&agent) {
            return Err(CodingAgentSettingError::AgentDisabled(agent));
        }
        self.default_agent = agent;
        self.normalize();
        Ok(())
    }

    /// Enables or disables an integrated coding agent, refusing to disable the
    /// default agent or an agent with active runs.
    pub fn set_agent_enabled(
        &mut self,
        agent: AgentType,
        enabled: bool,
        active_sessions: usize,
    ) -> Result<(), CodingAgentSettingError> {
        if !is_integrated_coding_agent(&agent) {
            return Err(CodingAgentSettingError::InvalidAgent(
                agent.as_str().to_string(),
            ));
        }
        if !enabled {
            if self.effective_default_agent() == agent {
                return Err(CodingAgentSettingError::CannotDisableDefault(agent));
            }
            if active_sessions > 0 {
                return Err(CodingAgentSettingError::HasActiveSessions {
                    agent,
                    count: active_sessions,
                });
            }
            if !self.disabled_agents.contains(&agent) {
                self.disabled_agents.push(agent);
            }
        } else {
            self.disabled_agents.retain(|item| item != &agent);
        }
        self.normalize();
        Ok(())
    }

    /// Sets or clears (`None` / blank) the user's default model override for `agent`.
    pub fn set_default_model(
        &mut self,
        agent: &AgentType,
        model_id: Option<&str>,
    ) -> Result<(), CodingAgentSettingError> {
        if !is_integrated_coding_agent(agent) {
            return Err(CodingAgentSettingError::InvalidAgent(
                agent.as_str().to_string(),
            ));
        }
        match model_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(clean) => {
                self.default_models
                    .insert(agent.as_str().to_string(), clean.to_string());
            }
            None => {
                self.default_models.remove(agent.as_str());
            }
        }
        self.normalize();
        Ok(())
    }
}

/// Source that produced the current model catalog slice for an agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelDiscoverySource {
    #[default]
    None,
    Cli,
    Rpc,
    AcpSessionProbe,
    CacheFile,
    Cached,
}

/// Latest binary resolution and model discovery status for a single coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDiscoveryStatus {
    pub agent_type: AgentType,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default)]
    pub source: ModelDiscoverySource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
}

impl AgentDiscoveryStatus {
    /// Builds an initial status entry from an optional resolved binary path.
    pub fn initial(agent_type: AgentType, binary_path: Option<String>) -> Self {
        let installed = binary_path.as_deref().is_some_and(|p| !p.trim().is_empty());
        Self {
            agent_type,
            installed,
            binary_path,
            source: ModelDiscoverySource::None,
            last_error: None,
            updated_at_ms: None,
        }
    }
}

/// Result returned by `AgentRuntime::refresh_models_with_options`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshModelsResult {
    pub catalog: AgentModelCatalog,
    #[serde(default)]
    pub statuses: Vec<AgentDiscoveryStatus>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::wire::AgentModelInfo;

    #[test]
    fn normalize_fixes_invalid_default_dedupes_disabled_and_drops_empty_models() {
        let mut settings = CodingAgentSettings {
            default_agent: AgentType::Other("foo".to_string()),
            disabled_agents: vec![
                AgentType::Antigravity,
                AgentType::Cline,
                AgentType::Cline,
                AgentType::Other("bar".to_string()),
            ],
            default_models: BTreeMap::from([
                ("unknown".to_string(), "m1".to_string()),
                ("codex".to_string(), "   ".to_string()),
                (
                    " Antigravity ".to_string(),
                    " gemini-4-neon-high ".to_string(),
                ),
            ]),
        };

        settings.normalize();

        assert_eq!(settings.default_agent, AgentType::Antigravity);
        assert_eq!(settings.disabled_agents, vec![AgentType::Cline]);
        assert_eq!(
            settings.default_models,
            BTreeMap::from([("antigravity".to_string(), "gemini-4-neon-high".to_string())])
        );
    }

    #[test]
    fn set_default_agent_rejects_disabled_and_invalid() {
        let mut settings = CodingAgentSettings::default();
        settings
            .set_agent_enabled(AgentType::Cline, false, 0)
            .expect("disable cline");

        assert_eq!(
            settings.set_default_agent(AgentType::Cline),
            Err(CodingAgentSettingError::AgentDisabled(AgentType::Cline))
        );
        assert_eq!(
            settings.set_default_agent(AgentType::Other("bogus".to_string())),
            Err(CodingAgentSettingError::InvalidAgent("bogus".to_string()))
        );

        settings
            .set_default_agent(AgentType::Codex)
            .expect("set codex default");
        assert_eq!(settings.default_agent, AgentType::Codex);
    }

    #[test]
    fn set_agent_enabled_rejects_default_and_active_sessions() {
        let mut settings = CodingAgentSettings::default();
        assert_eq!(
            settings.set_agent_enabled(AgentType::Antigravity, false, 0),
            Err(CodingAgentSettingError::CannotDisableDefault(
                AgentType::Antigravity
            ))
        );
        assert_eq!(
            settings.set_agent_enabled(AgentType::OpenCode, false, 2),
            Err(CodingAgentSettingError::HasActiveSessions {
                agent: AgentType::OpenCode,
                count: 2,
            })
        );

        settings
            .set_agent_enabled(AgentType::OpenCode, false, 0)
            .expect("disable opencode");
        assert!(!settings.is_enabled(&AgentType::OpenCode));
        settings
            .set_agent_enabled(AgentType::OpenCode, true, 0)
            .expect("re-enable opencode");
        assert!(settings.is_enabled(&AgentType::OpenCode));
    }

    #[test]
    fn resolve_effective_default_model_prefers_user_override_over_catalog_default() {
        let catalog = AgentModelCatalog {
            antigravity: vec![
                AgentModelInfo {
                    id: "cli-default".to_string(),
                    name: "CLI Default".to_string(),
                    provider: String::new(),
                    is_default: true,
                },
                AgentModelInfo {
                    id: "user-choice".to_string(),
                    name: "User Choice".to_string(),
                    provider: String::new(),
                    is_default: false,
                },
            ],
            ..AgentModelCatalog::default()
        };

        let mut settings = CodingAgentSettings::default();
        assert_eq!(
            settings.resolve_effective_default_model(&catalog, &AgentType::Antigravity),
            Some("cli-default".to_string())
        );

        settings
            .set_default_model(&AgentType::Antigravity, Some("user-choice"))
            .expect("set default model");
        assert_eq!(
            settings.resolve_effective_default_model(&catalog, &AgentType::Antigravity),
            Some("user-choice".to_string())
        );

        settings
            .set_default_model(&AgentType::Antigravity, Some("   "))
            .expect("clear default model");
        assert_eq!(
            settings.resolve_effective_default_model(&catalog, &AgentType::Antigravity),
            Some("cli-default".to_string())
        );
    }

    #[test]
    fn discovery_source_serializes_as_snake_case() {
        let status = AgentDiscoveryStatus {
            agent_type: AgentType::Antigravity,
            installed: true,
            binary_path: Some("/usr/local/bin/agy".to_string()),
            source: ModelDiscoverySource::AcpSessionProbe,
            last_error: None,
            updated_at_ms: Some(123),
        };
        let json = serde_json::to_value(&status).expect("serialize status");
        assert_eq!(json["source"], "acp_session_probe");
        assert_eq!(json["agentType"], "antigravity");
        assert_eq!(json["installed"], true);
    }
}
