use serde::{Deserialize, Serialize};

/// Category of a Git ref decoration attached to a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommitRefKind {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
    Stash,
    Other,
}

/// Visual badge metadata for a Git ref pointing at a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRefBadge {
    pub kind: CommitRefKind,
    pub label: String,
    pub is_current: bool,
}

/// Raw commit metadata used as input to the commit graph lane-layout algorithm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitGraphEntry {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    pub timestamp: i64,
    pub date: String,
    pub refs: Vec<CommitRefBadge>,
}

/// Directed edge segment drawn for a commit graph row between lane columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub color_index: usize,
    pub is_merge: bool,
    pub is_pass_through: bool,
}

/// One laid-out row in the commit graph ready for rendering by UI or API consumers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitGraphRow {
    pub entry: CommitGraphEntry,
    pub lane: usize,
    pub color_index: usize,
    pub active_lanes: usize,
    pub edges: Vec<GraphEdge>,
}

const DEFAULT_REMOTES: &[&str] = &["origin", "upstream"];

/// Parses Git `%D` ref decoration text into structured [`CommitRefBadge`] values.
///
/// Treats `origin/` and `upstream/` prefixes (as well as `refs/remotes/`) as remote branches.
/// Use [`parse_ref_decorations_with_remotes`] when exact repository remote names are known.
pub fn parse_ref_decorations(raw: &str) -> Vec<CommitRefBadge> {
    parse_ref_decorations_with_remotes(raw, DEFAULT_REMOTES)
}

/// Parses Git `%D` ref decoration text into structured [`CommitRefBadge`] values using an
/// explicit list of remote names to distinguish remote branches from slash-containing local
/// branch names (such as `feature/login`).
pub fn parse_ref_decorations_with_remotes(raw: &str, remote_names: &[&str]) -> Vec<CommitRefBadge> {
    let trimmed = raw
        .trim()
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw.trim());

    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut badges = Vec::new();
    for token in trimmed.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        badges.push(classify_ref_token(token, remote_names));
    }
    badges
}

fn classify_ref_token(token: &str, remote_names: &[&str]) -> CommitRefBadge {
    if let Some(target) = token.strip_prefix("HEAD -> ") {
        let label = target
            .trim()
            .strip_prefix("refs/heads/")
            .unwrap_or(target.trim());
        return CommitRefBadge {
            kind: CommitRefKind::LocalBranch,
            label: label.to_string(),
            is_current: true,
        };
    }

    if token == "HEAD" {
        return CommitRefBadge {
            kind: CommitRefKind::Head,
            label: "HEAD".to_string(),
            is_current: true,
        };
    }

    if let Some(tag) = token.strip_prefix("tag: ") {
        let label = tag.trim().strip_prefix("refs/tags/").unwrap_or(tag.trim());
        return CommitRefBadge {
            kind: CommitRefKind::Tag,
            label: label.to_string(),
            is_current: false,
        };
    }

    if let Some(branch) = token.strip_prefix("refs/heads/") {
        return CommitRefBadge {
            kind: CommitRefKind::LocalBranch,
            label: branch.to_string(),
            is_current: false,
        };
    }

    if let Some(remote) = token.strip_prefix("refs/remotes/") {
        return CommitRefBadge {
            kind: CommitRefKind::RemoteBranch,
            label: remote.to_string(),
            is_current: false,
        };
    }

    if let Some(tag) = token.strip_prefix("refs/tags/") {
        return CommitRefBadge {
            kind: CommitRefKind::Tag,
            label: tag.to_string(),
            is_current: false,
        };
    }

    if token == "refs/stash" || token.starts_with("stash@{") {
        let label = if token == "refs/stash" {
            "stash"
        } else {
            token
        };
        return CommitRefBadge {
            kind: CommitRefKind::Stash,
            label: label.to_string(),
            is_current: false,
        };
    }

    if token.starts_with("refs/") {
        return CommitRefBadge {
            kind: CommitRefKind::Other,
            label: token.to_string(),
            is_current: false,
        };
    }

    if let Some((prefix, rest)) = token.split_once('/')
        && !rest.is_empty()
        && remote_names.contains(&prefix)
    {
        return CommitRefBadge {
            kind: CommitRefKind::RemoteBranch,
            label: token.to_string(),
            is_current: false,
        };
    }

    CommitRefBadge {
        kind: CommitRefKind::LocalBranch,
        label: token.to_string(),
        is_current: false,
    }
}

/// Computes a deterministic column lane layout and routing edges for commits ordered for display
/// (newest / topological heads first).
///
/// Handles:
/// - Empty input (returns an empty `Vec`)
/// - Linear history chains (single lane, constant color)
/// - Branching / forks (converging edges into existing parent lanes)
/// - Merge commits (secondary parent edges routing to existing or newly allocated lanes)
/// - Root / orphan commits (releases lanes for reuse by subsequent branches)
pub fn compute_commit_graph_layout(entries: Vec<CommitGraphEntry>) -> Vec<CommitGraphRow> {
    if entries.is_empty() {
        return Vec::new();
    }

    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut lane_colors: Vec<usize> = Vec::new();
    let mut next_color: usize = 0;
    let mut rows = Vec::with_capacity(entries.len());

    for entry in entries {
        let matching_lanes: Vec<usize> = lanes
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                if slot.as_deref() == Some(entry.sha.as_str()) {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();

        let mut edges = Vec::new();
        let (commit_lane, commit_color) = if let Some(&primary) = matching_lanes.first() {
            let color = lane_colors[primary];
            for &dup in &matching_lanes[1..] {
                edges.push(GraphEdge {
                    from_lane: dup,
                    to_lane: primary,
                    color_index: lane_colors[dup],
                    is_merge: false,
                    is_pass_through: false,
                });
                lanes[dup] = None;
            }
            (primary, color)
        } else {
            let color = next_color;
            next_color = next_color.saturating_add(1);
            let slot = allocate_lane(&mut lanes, &mut lane_colors, color);
            lanes[slot] = Some(entry.sha.clone());
            (slot, color)
        };

        // Record vertical pass-through edges for all unrelated active lanes.
        for (idx, slot) in lanes.iter().enumerate() {
            if idx != commit_lane && slot.is_some() {
                edges.push(GraphEdge {
                    from_lane: idx,
                    to_lane: idx,
                    color_index: lane_colors[idx],
                    is_merge: false,
                    is_pass_through: true,
                });
            }
        }

        if let Some((first_parent, secondary_parents)) = entry.parents.split_first() {
            if let Some(existing_lane) =
                find_lane_expecting(&lanes, first_parent, Some(commit_lane))
            {
                edges.push(GraphEdge {
                    from_lane: commit_lane,
                    to_lane: existing_lane,
                    color_index: commit_color,
                    is_merge: false,
                    is_pass_through: false,
                });
                lanes[commit_lane] = None;
            } else {
                lanes[commit_lane] = Some(first_parent.clone());
                edges.push(GraphEdge {
                    from_lane: commit_lane,
                    to_lane: commit_lane,
                    color_index: commit_color,
                    is_merge: false,
                    is_pass_through: false,
                });
            }

            for parent_sha in secondary_parents {
                if let Some(existing_lane) = find_lane_expecting(&lanes, parent_sha, None) {
                    edges.push(GraphEdge {
                        from_lane: commit_lane,
                        to_lane: existing_lane,
                        color_index: lane_colors[existing_lane],
                        is_merge: true,
                        is_pass_through: false,
                    });
                } else {
                    let color = next_color;
                    next_color = next_color.saturating_add(1);
                    let target = allocate_lane(&mut lanes, &mut lane_colors, color);
                    lanes[target] = Some(parent_sha.clone());
                    edges.push(GraphEdge {
                        from_lane: commit_lane,
                        to_lane: target,
                        color_index: color,
                        is_merge: true,
                        is_pass_through: false,
                    });
                }
            }
        } else {
            // Root or orphan commit: release the lane so later branches can reuse it.
            lanes[commit_lane] = None;
        }

        let max_edge_lane = edges
            .iter()
            .map(|e| e.from_lane.max(e.to_lane))
            .max()
            .unwrap_or(commit_lane);
        let active_lanes = commit_lane.max(max_edge_lane).saturating_add(1);

        trim_trailing_free_lanes(&mut lanes, &mut lane_colors);

        rows.push(CommitGraphRow {
            entry,
            lane: commit_lane,
            color_index: commit_color,
            active_lanes,
            edges,
        });
    }

    rows
}

fn allocate_lane(
    lanes: &mut Vec<Option<String>>,
    lane_colors: &mut Vec<usize>,
    color: usize,
) -> usize {
    if let Some(idx) = lanes.iter().position(Option::is_none) {
        lane_colors[idx] = color;
        idx
    } else {
        let idx = lanes.len();
        lanes.push(None);
        lane_colors.push(color);
        idx
    }
}

fn find_lane_expecting(
    lanes: &[Option<String>],
    sha: &str,
    skip_lane: Option<usize>,
) -> Option<usize> {
    lanes.iter().enumerate().find_map(|(idx, slot)| {
        if Some(idx) != skip_lane && slot.as_deref() == Some(sha) {
            Some(idx)
        } else {
            None
        }
    })
}

fn trim_trailing_free_lanes(lanes: &mut Vec<Option<String>>, lane_colors: &mut Vec<usize>) {
    while lanes.last().is_some_and(Option::is_none) {
        lanes.pop();
        lane_colors.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(sha: &str, parents: &[&str], refs: Vec<CommitRefBadge>) -> CommitGraphEntry {
        let short_sha = sha.chars().take(7).collect();
        CommitGraphEntry {
            sha: sha.to_string(),
            short_sha,
            parents: parents.iter().map(|p| (*p).to_string()).collect(),
            subject: format!("commit {sha}"),
            author: "Test Author".to_string(),
            author_email: "test@example.com".to_string(),
            timestamp: 1_700_000_000,
            date: "2026-12-30T10:00:00Z".to_string(),
            refs,
        }
    }

    #[test]
    fn empty_input_returns_empty_layout() {
        let rows = compute_commit_graph_layout(Vec::new());
        assert!(rows.is_empty());
    }

    #[test]
    fn parse_ref_decorations_handles_heads_branches_tags_remotes_and_stash() {
        assert!(parse_ref_decorations("").is_empty());
        assert!(parse_ref_decorations("   (  )  ").is_empty());

        let badges = parse_ref_decorations(
            "HEAD -> main, origin/main, feature/login, tag: v1.2.0, refs/stash, refs/remotes/fork/dev",
        );
        assert_eq!(
            badges,
            vec![
                CommitRefBadge {
                    kind: CommitRefKind::LocalBranch,
                    label: "main".to_string(),
                    is_current: true,
                },
                CommitRefBadge {
                    kind: CommitRefKind::RemoteBranch,
                    label: "origin/main".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::LocalBranch,
                    label: "feature/login".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::Tag,
                    label: "v1.2.0".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::Stash,
                    label: "stash".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::RemoteBranch,
                    label: "fork/dev".to_string(),
                    is_current: false,
                },
            ]
        );

        let detached =
            parse_ref_decorations("(HEAD, tag: v0.1.0, refs/heads/topic, refs/notes/ci)");
        assert_eq!(
            detached,
            vec![
                CommitRefBadge {
                    kind: CommitRefKind::Head,
                    label: "HEAD".to_string(),
                    is_current: true,
                },
                CommitRefBadge {
                    kind: CommitRefKind::Tag,
                    label: "v0.1.0".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::LocalBranch,
                    label: "topic".to_string(),
                    is_current: false,
                },
                CommitRefBadge {
                    kind: CommitRefKind::Other,
                    label: "refs/notes/ci".to_string(),
                    is_current: false,
                },
            ]
        );

        let custom_remotes =
            parse_ref_decorations_with_remotes("corp/main, feature/foo", &["corp"]);
        assert_eq!(custom_remotes[0].kind, CommitRefKind::RemoteBranch);
        assert_eq!(custom_remotes[1].kind, CommitRefKind::LocalBranch);
    }

    #[test]
    fn linear_chain_stays_on_single_lane() {
        let entries = vec![
            make_entry("c3", &["c2"], parse_ref_decorations("HEAD -> main")),
            make_entry("c2", &["c1"], vec![]),
            make_entry("c1", &[], vec![]),
        ];

        let rows = compute_commit_graph_layout(entries);
        assert_eq!(rows.len(), 3);

        for row in &rows {
            assert_eq!(row.lane, 0);
            assert_eq!(row.color_index, 0);
            assert_eq!(row.active_lanes, 1);
        }
        assert_eq!(
            rows[0].edges,
            vec![GraphEdge {
                from_lane: 0,
                to_lane: 0,
                color_index: 0,
                is_merge: false,
                is_pass_through: false,
            }]
        );
        assert_eq!(
            rows[1].edges,
            vec![GraphEdge {
                from_lane: 0,
                to_lane: 0,
                color_index: 0,
                is_merge: false,
                is_pass_through: false,
            }]
        );
        assert!(rows[2].edges.is_empty());
    }

    #[test]
    fn merge_commit_emits_merge_edge_and_converges_cleanly() {
        // M merges C (secondary) into B (first parent); both branch from A.
        let entries = vec![
            make_entry("m", &["b", "c"], parse_ref_decorations("HEAD -> main")),
            make_entry("c", &["a"], vec![]),
            make_entry("b", &["a"], vec![]),
            make_entry("a", &[], vec![]),
        ];

        let rows = compute_commit_graph_layout(entries);
        assert_eq!(rows.len(), 4);

        // Merge commit M sits on lane 0 and emits both first-parent and merge edge.
        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[0].active_lanes, 2);
        assert!(rows[0].edges.contains(&GraphEdge {
            from_lane: 0,
            to_lane: 0,
            color_index: 0,
            is_merge: false,
            is_pass_through: false,
        }));
        assert!(rows[0].edges.contains(&GraphEdge {
            from_lane: 0,
            to_lane: 1,
            color_index: 1,
            is_merge: true,
            is_pass_through: false,
        }));

        // C sits on lane 1 while lane 0 passes through.
        assert_eq!(rows[1].lane, 1);
        assert!(rows[1].edges.contains(&GraphEdge {
            from_lane: 0,
            to_lane: 0,
            color_index: 0,
            is_merge: false,
            is_pass_through: true,
        }));

        // B sits on lane 0 and converges into lane 1 which already expects A.
        assert_eq!(rows[2].lane, 0);
        assert!(rows[2].edges.contains(&GraphEdge {
            from_lane: 0,
            to_lane: 1,
            color_index: 0,
            is_merge: false,
            is_pass_through: false,
        }));

        // Root A sits on lane 1 with no outgoing edges.
        assert_eq!(rows[3].lane, 1);
        assert!(rows[3].edges.is_empty());
    }

    #[test]
    fn lane_reuse_after_branch_convergence_and_orphan_root() {
        let entries = vec![
            make_entry("tip1", &["base"], vec![]),
            make_entry("tip2", &["base"], vec![]),
            make_entry("tip3", &["base"], vec![]),
            make_entry("base", &[], vec![]),
            make_entry("orphan", &[], vec![]),
        ];

        let rows = compute_commit_graph_layout(entries);
        assert_eq!(rows.len(), 5);

        assert_eq!(rows[0].lane, 0);
        assert_eq!(rows[1].lane, 1);
        // After tip2 converges into base on lane 0, lane 1 is freed and reused by tip3.
        assert_eq!(rows[2].lane, 1);
        assert_eq!(rows[2].active_lanes, 2);
        // Root base closes lane 0 so orphan reuses lane 0.
        assert_eq!(rows[3].lane, 0);
        assert_eq!(rows[4].lane, 0);
        assert_eq!(rows[4].active_lanes, 1);
    }

    #[test]
    fn layout_is_deterministic() {
        let build = || {
            vec![
                make_entry("m", &["b", "c"], parse_ref_decorations("HEAD -> main")),
                make_entry("c", &["a"], parse_ref_decorations("feature/x")),
                make_entry("b", &["a"], vec![]),
                make_entry("a", &[], vec![]),
            ]
        };

        let first = compute_commit_graph_layout(build());
        let second = compute_commit_graph_layout(build());
        assert_eq!(first, second);
    }
}
