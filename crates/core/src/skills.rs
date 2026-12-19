use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;

/// Maximum number of Unicode scalar characters retained in a parsed skill description.
const MAX_SKILL_DESCRIPTION_CHARS: usize = 95;

/// Metadata for an installed skill or built-in slash command discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub source: String,
    pub path: String,
    pub workspace_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_binding: Option<crate::extensions::ExtensionModelBinding>,
}

/// Parses YAML frontmatter (`name` and `description`) from a `SKILL.md` file.
///
/// Falls back to `fallback_name` when frontmatter or `name:` is absent, supports
/// single-line values, quoted scalars, and YAML block scalars (`|`, `|-`, `|+`,
/// `>`, `>-`, `>+`), and truncates descriptions longer than 95 characters with `"..."`
/// on UTF-8 character boundaries.
pub fn parse_skill_frontmatter(content: &str, fallback_name: &str) -> SkillInfo {
    let mut name = fallback_name.trim().to_string();
    let mut desc = String::new();

    let normalized = content.replace("\r\n", "\n");
    let trimmed = normalized.trim();
    if let Some(rest) = trimmed.strip_prefix("---")
        && let Some(end_idx) = rest.find("\n---")
    {
        let fm = &rest[..end_idx];
        let mut collecting_desc = false;
        let mut desc_lines: Vec<String> = Vec::new();

        for line in fm.split('\n') {
            if collecting_desc {
                if line.starts_with(' ') || line.starts_with('\t') {
                    let part = line.trim();
                    if !part.is_empty() {
                        desc_lines.push(part.to_string());
                    }
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                collecting_desc = false;
            }

            let l = line.trim();
            if let Some(raw_val) = l.strip_prefix("name:") {
                let val = raw_val.trim().trim_matches(['"', '\'']);
                if !val.is_empty() {
                    name = val.to_string();
                }
            } else if let Some(raw_val) = l.strip_prefix("description:") {
                let val = raw_val.trim().trim_matches(['"', '\'']);
                match val {
                    "|" | "|-" | "|+" | ">" | ">-" | ">+" => {
                        collecting_desc = true;
                        desc_lines.clear();
                    }
                    "" => {}
                    _ => {
                        desc = val.to_string();
                    }
                }
            }
        }

        if desc.is_empty() && !desc_lines.is_empty() {
            desc = desc_lines.join(" ");
        }
    }

    if let Some((byte_idx, _)) = desc.char_indices().nth(MAX_SKILL_DESCRIPTION_CHARS) {
        desc.truncate(byte_idx);
        desc.push_str("...");
    }

    SkillInfo {
        name,
        description: desc,
        source: String::new(),
        path: String::new(),
        workspace_path: String::new(),
        model_binding: None,
    }
}

/// Discovers installed skills across global, plugin, builtin, and workspace directories,
/// plus the built-in Antigravity slash command shortcuts.
///
/// Deduplicates case-insensitively by `(workspace_path, name)` keeping the first-seen
/// entry in deterministic sorted directory order, and returns results sorted by
/// `(name, workspace_path)`.
pub fn discover_installed_skills(
    home_dir: Option<&Path>,
    workspace_paths: &[PathBuf],
) -> Vec<SkillInfo> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if let Some(home) = home_dir {
        let global_dirs = [
            (home.join(".gemini").join("config").join("skills"), "global"),
            (home.join(".agents").join("skills"), "global"),
            (home.join(".claude").join("skills"), "global"),
            (home.join(".codex").join("skills"), "codex"),
            (
                home.join(".config").join("opencode").join("skills"),
                "opencode",
            ),
        ];
        for (dir, source) in global_dirs {
            scan_skills_dir(&dir, source, "", &mut seen, &mut out);
        }

        let plugins_dir = home.join(".gemini").join("config").join("plugins");
        for entry in sorted_dir_entries(&plugins_dir) {
            let plugin_name = entry.file_name().to_string_lossy().into_owned();
            if plugin_name.starts_with('.') || !entry.path().is_dir() {
                continue;
            }
            scan_skills_dir(
                &entry.path().join("skills"),
                &plugin_name,
                "",
                &mut seen,
                &mut out,
            );
        }

        scan_skills_dir(
            &home
                .join(".gemini")
                .join("antigravity")
                .join("builtin")
                .join("skills"),
            "builtin",
            "",
            &mut seen,
            &mut out,
        );
    }

    for ws in workspace_paths {
        let clean_ws = normalize_workspace_path(&ws.to_string_lossy());
        if clean_ws.is_empty() {
            continue;
        }
        let ws_path = Path::new(&clean_ws);
        let root_label = ws_path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("workspace");
        for sub in [".agents", ".claude", ".opencode"] {
            scan_skills_dir(
                &ws_path.join(sub).join("skills"),
                root_label,
                &clean_ws,
                &mut seen,
                &mut out,
            );
        }
    }

    const BUILTIN_SLASH_COMMANDS: [(&str, &str, &str); 10] = [
        (
            "brainstorming",
            "Design features and clarify requirements through questions before coding",
            "superpowers",
        ),
        (
            "writing-plans",
            "Create detailed step-by-step implementation plans before writing code",
            "superpowers",
        ),
        (
            "systematic-debugging",
            "Find root causes and resolve bugs systematically",
            "superpowers",
        ),
        (
            "test-driven-development",
            "Write tests before implementation code (TDD Red-Green-Refactor)",
            "superpowers",
        ),
        (
            "verification-before-completion",
            "Run tests and verify results before claiming completion",
            "superpowers",
        ),
        (
            "executing-plans",
            "Execute implementation plans task by task",
            "superpowers",
        ),
        (
            "plan",
            "Plan step-by-step execution for complex tasks",
            "slash",
        ),
        (
            "goal",
            "Run long-running tasks autonomously until the goal is achieved",
            "slash",
        ),
        (
            "boost",
            "Perform deep multi-perspective analysis and rigorous verification",
            "slash",
        ),
        ("compact", "Summarize long conversation context", "slash"),
    ];

    for (name, description, source) in BUILTIN_SLASH_COMMANDS {
        if seen.insert((String::new(), name.to_lowercase())) {
            out.push(SkillInfo {
                name: name.to_string(),
                description: description.to_string(),
                source: source.to_string(),
                path: String::new(),
                workspace_path: String::new(),
                model_binding: None,
            });
        }
    }

    out.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.workspace_path.cmp(&b.workspace_path))
    });
    out
}

/// Filters `all_skills` to global skills and workspace skills matching `workspace_path`.
///
/// When a workspace skill and a global skill share the same case-insensitive `name`,
/// the workspace skill overrides the global skill. Results are sorted by `name` ASC.
pub fn skills_for_workspace<'a>(
    all_skills: &'a [SkillInfo],
    workspace_path: &str,
) -> Vec<&'a SkillInfo> {
    let norm_ws = normalize_workspace_path(workspace_path);
    let mut by_name: HashMap<String, &'a SkillInfo> = HashMap::new();

    for skill in all_skills {
        let is_global = skill.workspace_path.trim().is_empty();
        let is_matching_workspace =
            !norm_ws.is_empty() && normalize_workspace_path(&skill.workspace_path) == norm_ws;
        if !is_global && !is_matching_workspace {
            continue;
        }

        let key = skill.name.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }

        match by_name.get(&key) {
            None => {
                by_name.insert(key, skill);
            }
            Some(existing)
                if existing.workspace_path.trim().is_empty() && is_matching_workspace =>
            {
                by_name.insert(key, skill);
            }
            Some(_) => {}
        }
    }

    let mut result: Vec<&'a SkillInfo> = by_name.into_values().collect();
    result.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.workspace_path.cmp(&b.workspace_path))
    });
    result
}

fn normalize_workspace_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        "/".to_string()
    } else {
        stripped.to_string()
    }
}

fn sorted_dir_entries(dir: &Path) -> Vec<fs::DirEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<fs::DirEntry> = read_dir.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

fn scan_skills_dir(
    dir: &Path,
    source_label: &str,
    workspace_path: &str,
    seen: &mut HashSet<(String, String)>,
    out: &mut Vec<SkillInfo>,
) {
    let clean_ws = normalize_workspace_path(workspace_path);
    let clean_ws_lower = clean_ws.to_lowercase();

    for entry in sorted_dir_entries(dir) {
        let dir_name = entry.file_name().to_string_lossy().into_owned();
        if dir_name.starts_with('.') || !entry.path().is_dir() {
            continue;
        }
        let skill_file = entry.path().join("SKILL.md");
        let Ok(content) = fs::read_to_string(&skill_file) else {
            continue;
        };
        let mut info = parse_skill_frontmatter(&content, &dir_name);
        let name_key = info.name.trim().to_lowercase();
        if name_key.is_empty() {
            continue;
        }
        if !seen.insert((clean_ws_lower.clone(), name_key)) {
            continue;
        }
        info.source = source_label.to_string();
        info.path = skill_file.to_string_lossy().into_owned();
        info.workspace_path = clean_ws.clone();
        out.push(info);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-skills-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_skill(base: &Path, dir_name: &str, content: &str) {
        let skill_dir = base.join(dir_name);
        fs::create_dir_all(&skill_dir).unwrap();
        fs::write(skill_dir.join("SKILL.md"), content).unwrap();
    }

    #[test]
    fn parse_skill_frontmatter_handles_single_line_block_scalars_crlf_quotes_and_utf8_truncation() {
        // Single-line with quotes and CRLF
        let crlf_content = "---\r\nname: \"quoted-skill\"\r\ndescription: 'Single line description'\r\n---\r\n# Body\r\n";
        let info = parse_skill_frontmatter(crlf_content, "fallback");
        assert_eq!(info.name, "quoted-skill");
        assert_eq!(info.description, "Single line description");

        // Block scalar variants: |, |-, |+, >, >-, >+
        for indicator in ["|", "|-", "|+", ">", ">-", ">+"] {
            let content = format!(
                "---\nname: block-skill\ndescription: {indicator}\n  First line of description\n  Second line here\nother: value\n---\nBody"
            );
            let parsed = parse_skill_frontmatter(&content, "fallback");
            assert_eq!(parsed.name, "block-skill");
            assert_eq!(
                parsed.description,
                "First line of description Second line here"
            );
        }

        // Fallback name when frontmatter is absent or name is missing
        let no_fm = "# Just markdown without frontmatter";
        let fallback = parse_skill_frontmatter(no_fm, "  my-fallback  ");
        assert_eq!(fallback.name, "my-fallback");
        assert_eq!(fallback.description, "");

        // Exact 95-char description should not be truncated
        let exact_desc = "ả".repeat(95);
        let exact_content = format!("---\nname: exact-skill\ndescription: {exact_desc}\n---\n");
        let exact = parse_skill_frontmatter(&exact_content, "fallback");
        assert_eq!(exact.description, exact_desc);

        // UTF-8 safe 95-char truncation (multi-byte Vietnamese chars)
        let long_desc = "ả".repeat(100);
        let utf8_content = format!("---\nname: utf8-skill\ndescription: {long_desc}\n---\n");
        let truncated = parse_skill_frontmatter(&utf8_content, "fallback");
        assert_eq!(truncated.description, format!("{}...", "ả".repeat(95)));
        assert_eq!(truncated.description.chars().count(), 98);
    }

    #[test]
    fn discover_installed_skills_scans_precedence_dedupes_and_includes_builtin_slash_commands() {
        let temp = TempDir::new("discover");
        let home = temp.path().join("home");
        let ws = temp.path().join("projects").join("my-repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&ws).unwrap();

        // Global precedence: .gemini/config/skills wins over .agents/skills, .claude/skills, .codex/skills, .config/opencode/skills
        write_skill(
            &home.join(".gemini/config/skills"),
            "shared-skill",
            "---\nname: shared-skill\ndescription: From gemini config\n---\n",
        );
        write_skill(
            &home.join(".agents/skills"),
            "shared-skill",
            "---\nname: Shared-Skill\ndescription: Should lose to gemini config\n---\n",
        );
        write_skill(
            &home.join(".claude/skills"),
            "claude-only",
            "---\nname: claude-only\ndescription: From claude\n---\n",
        );
        write_skill(
            &home.join(".codex/skills"),
            "codex-only",
            "---\nname: codex-only\ndescription: From codex\n---\n",
        );
        write_skill(
            &home.join(".config/opencode/skills"),
            "opencode-only",
            "---\nname: opencode-only\ndescription: From opencode\n---\n",
        );

        // Hidden directory should be skipped
        write_skill(
            &home.join(".agents/skills"),
            ".hidden-skill",
            "---\nname: hidden-skill\ndescription: Hidden\n---\n",
        );

        // Plugins: .gemini/config/plugins/*/skills (skip hidden plugin dir)
        write_skill(
            &home.join(".gemini/config/plugins/superpowers/skills"),
            "brainstorming",
            "---\nname: brainstorming\ndescription: Custom plugin brainstorming overrides builtin slash\n---\n",
        );
        write_skill(
            &home.join(".gemini/config/plugins/.hidden-plugin/skills"),
            "secret-plugin-skill",
            "---\nname: secret-plugin-skill\ndescription: Ignored\n---\n",
        );

        // Builtin dir
        write_skill(
            &home.join(".gemini/antigravity/builtin/skills"),
            "agy-builtin",
            "---\nname: agy-builtin\ndescription: Builtin skill\n---\n",
        );

        // Workspace dirs (.agents/skills, .claude/skills, .opencode/skills)
        write_skill(
            &ws.join(".agents/skills"),
            "shared-skill",
            "---\nname: shared-skill\ndescription: Workspace copy allowed alongside global\n---\n",
        );
        write_skill(
            &ws.join(".claude/skills"),
            "shared-skill",
            "---\nname: shared-skill\ndescription: Workspace claude duplicate ignored\n---\n",
        );
        write_skill(
            &ws.join(".opencode/skills"),
            "ws-opencode",
            "---\nname: ws-opencode\ndescription: Workspace opencode\n---\n",
        );

        // Pass workspace path with trailing slash to verify normalization
        let ws_with_slash = PathBuf::from(format!("{}/", ws.display()));
        let skills = discover_installed_skills(Some(&home), &[ws_with_slash]);

        // Verify sorted by (name, workspace_path)
        let mut expected_order = skills.clone();
        expected_order.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.workspace_path.cmp(&b.workspace_path))
        });
        assert_eq!(skills, expected_order);

        let clean_ws = ws.to_string_lossy().into_owned();

        // Global shared-skill came from .gemini/config/skills
        let global_shared = skills
            .iter()
            .find(|s| s.name == "shared-skill" && s.workspace_path.is_empty())
            .unwrap();
        assert_eq!(global_shared.source, "global");
        assert_eq!(global_shared.description, "From gemini config");

        // Workspace shared-skill coexists with global and came from .agents/skills
        let ws_shared = skills
            .iter()
            .find(|s| s.name == "shared-skill" && s.workspace_path == clean_ws)
            .unwrap();
        assert_eq!(ws_shared.source, "my-repo");
        assert_eq!(
            ws_shared.description,
            "Workspace copy allowed alongside global"
        );

        // Hidden skills / hidden plugins excluded
        assert!(!skills.iter().any(|s| s.name == "hidden-skill"));
        assert!(!skills.iter().any(|s| s.name == "secret-plugin-skill"));

        // Sources verified
        assert_eq!(
            skills
                .iter()
                .find(|s| s.name == "claude-only")
                .unwrap()
                .source,
            "global"
        );
        assert_eq!(
            skills
                .iter()
                .find(|s| s.name == "codex-only")
                .unwrap()
                .source,
            "codex"
        );
        assert_eq!(
            skills
                .iter()
                .find(|s| s.name == "opencode-only")
                .unwrap()
                .source,
            "opencode"
        );
        assert_eq!(
            skills
                .iter()
                .find(|s| s.name == "agy-builtin")
                .unwrap()
                .source,
            "builtin"
        );
        assert_eq!(
            skills
                .iter()
                .find(|s| s.name == "ws-opencode")
                .unwrap()
                .source,
            "my-repo"
        );

        // Plugin brainstorming overrode builtin slash command; remaining builtin slash commands present
        let brainstorming = skills.iter().find(|s| s.name == "brainstorming").unwrap();
        assert_eq!(brainstorming.source, "superpowers");
        assert_eq!(
            brainstorming.description,
            "Custom plugin brainstorming overrides builtin slash"
        );

        for cmd in [
            "writing-plans",
            "systematic-debugging",
            "test-driven-development",
            "verification-before-completion",
            "executing-plans",
            "plan",
            "goal",
            "boost",
            "compact",
        ] {
            assert!(
                skills.iter().any(|s| s.name == cmd),
                "missing builtin command {cmd}"
            );
        }

        // home_dir = None still returns the 10 builtin slash commands
        let builtins_only = discover_installed_skills(None, &[]);
        assert_eq!(builtins_only.len(), 10);
    }

    #[test]
    fn skills_for_workspace_filters_by_project_and_prefers_workspace_over_global_on_collision() {
        let all_skills = vec![
            SkillInfo {
                name: "Alpha".to_string(),
                description: "Global Alpha".to_string(),
                source: "global".to_string(),
                path: "/home/.agents/skills/alpha/SKILL.md".to_string(),
                workspace_path: String::new(),
                model_binding: None,
            },
            SkillInfo {
                name: "alpha".to_string(),
                description: "Workspace Alpha".to_string(),
                source: "repo-a".to_string(),
                path: "/ws/repo-a/.agents/skills/alpha/SKILL.md".to_string(),
                workspace_path: "/ws/repo-a".to_string(),
                model_binding: None,
            },
            SkillInfo {
                name: "beta".to_string(),
                description: "Other Workspace Beta".to_string(),
                source: "repo-b".to_string(),
                path: "/ws/repo-b/.agents/skills/beta/SKILL.md".to_string(),
                workspace_path: "/ws/repo-b".to_string(),
                model_binding: None,
            },
            SkillInfo {
                name: "zeta".to_string(),
                description: "Global Zeta".to_string(),
                source: "slash".to_string(),
                path: String::new(),
                workspace_path: String::new(),
                model_binding: None,
            },
        ];

        let filtered = skills_for_workspace(&all_skills, " /ws/repo-a/ ");
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].name, "alpha");
        assert_eq!(filtered[0].description, "Workspace Alpha");
        assert_eq!(filtered[1].name, "zeta");

        let globals_only = skills_for_workspace(&all_skills, "");
        assert_eq!(globals_only.len(), 2);
        assert_eq!(globals_only[0].name, "Alpha");
        assert_eq!(globals_only[1].name, "zeta");
    }

    #[test]
    fn skill_info_serializes_with_camel_case() {
        let info = SkillInfo {
            name: "tdd".to_string(),
            description: "Write tests first".to_string(),
            source: "global".to_string(),
            path: "/home/.agents/skills/tdd/SKILL.md".to_string(),
            workspace_path: "/ws/demo".to_string(),
            model_binding: None,
        };
        let value = serde_json::to_value(&info).expect("SkillInfo should serialize");
        assert_eq!(
            value,
            serde_json::json!({
                "name": "tdd",
                "description": "Write tests first",
                "source": "global",
                "path": "/home/.agents/skills/tdd/SKILL.md",
                "workspacePath": "/ws/demo",
            })
        );
    }
}
