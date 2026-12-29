use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use url::Url;

use crate::gitdiff::{DiffFileStatus, DiffFileSummary, SessionFileDiff};
use crate::gitforge::lineage::{extract_cherry_pick_parent_number, parse_pr_unified_patch};
use crate::gitforge::models::{
    CreateRemoteRepoInput, CreatedRemoteRepo, GitAccountRecord, GitNamespace, GitProvider,
    OpenPRsResult, PRCherryPickInput, PRCherryPickResult, PRCreateInput, PRCreateResult,
    PRDetailBundle, PRMergeInput, PRMergeResult, PRReviewInput, PRReviewSubmitResult,
    PullRequestCheck, PullRequestComment, PullRequestCommit, PullRequestDetail,
    PullRequestDiffRefs, PullRequestReviewThread, PullRequestStage, PullRequestSummary,
    RemoteRepoCandidate, RepoBranch, ReviewLineSide, WatchedRepo, now_epoch_ms, redact_token,
    resolve_same_origin_url, url_encode_path_segment, url_encode_query_value,
};
use crate::gitforge::transport::{
    ACTION_TIMEOUT, GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse,
    GitForgeHttpTransport, LIST_TIMEOUT, MAX_ERROR_BODY_BYTES,
};
use crate::models::deserialize_null_default;
use crate::time_parse::parse_flexible_timestamp_ms;

const DEFAULT_GITLAB_BASE_URL: &str = "https://gitlab.com";
const GITFORGE_USER_AGENT: &str = "agent-desk";
const GITLAB_REQUEST_CHANGES_PREFIX: &str = "**[Changes requested]**\n\n";
const LEGACY_GITLAB_REQUEST_CHANGES_PREFIX: &str = "**[Yêu cầu chỉnh sửa]**\n\n";
const MAX_PAGINATION_PAGES: usize = 5;
const MAX_PR_FILES: usize = 500;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

/// GitLab REST API v4 provider backed by a pluggable [`GitForgeHttpTransport`].
pub struct GitLabProvider {
    transport: Arc<dyn GitForgeHttpTransport>,
}

impl GitLabProvider {
    pub fn new(transport: Arc<dyn GitForgeHttpTransport>) -> Self {
        Self { transport }
    }

    pub fn verify_account(
        &self,
        acc: &GitAccountRecord,
    ) -> Result<(String, String), GitForgeError> {
        let (user, _headers, _status): (GlUser, _, _) =
            self.do_json(acc, "GET", "/user", "", None, LIST_TIMEOUT)?;
        Ok((user.username, user.avatar_url))
    }

    pub fn list_remote_repos(
        &self,
        acc: &GitAccountRecord,
        query: &str,
    ) -> Result<Vec<RemoteRepoCandidate>, GitForgeError> {
        let trimmed_query = query.trim();
        let mut next_path =
            "/projects?membership=true&simple=true&order_by=last_activity_at&per_page=50"
                .to_string();
        if !trimmed_query.is_empty() {
            next_path.push_str("&search=");
            next_path.push_str(&url_encode_query_value(trimmed_query));
        }

        let mut candidates = Vec::new();
        for _ in 0..MAX_PAGINATION_PAGES {
            if next_path.is_empty() {
                break;
            }
            let (projects, headers, _status): (Vec<GlProject>, _, _) =
                self.do_json(acc, "GET", &next_path, "", None, LIST_TIMEOUT)?;
            for proj in projects {
                candidates.push(RemoteRepoCandidate {
                    full_name: proj.path_with_namespace,
                    default_branch: proj.default_branch,
                    web_url: proj.web_url,
                    private: proj.visibility == "private" || proj.visibility == "internal",
                    already_watched: false,
                    local_project_name: String::new(),
                });
            }
            next_path = next_gitlab_page(self.api_base_url(acc), &next_path, &headers)
                .map_err(|e| GitForgeError::Upstream(redact_token(&e, &acc.token)))?;
        }
        Ok(candidates)
    }

    pub fn list_namespaces(
        &self,
        acc: &GitAccountRecord,
    ) -> Result<Vec<GitNamespace>, GitForgeError> {
        let (namespaces, _, _): (Vec<GlNamespace>, _, _) = self.do_json(
            acc,
            "GET",
            "/namespaces?per_page=100",
            "",
            None,
            LIST_TIMEOUT,
        )?;
        let out = namespaces
            .into_iter()
            .filter(|ns| ns.id > 0 && !ns.full_path.trim().is_empty())
            .map(|ns| {
                let kind = if ns.kind.eq_ignore_ascii_case("group") {
                    "group".to_string()
                } else {
                    "user".to_string()
                };
                GitNamespace {
                    id: ns.id.to_string(),
                    name: if ns.name.trim().is_empty() {
                        ns.full_path.clone()
                    } else {
                        ns.name
                    },
                    full_path: ns.full_path,
                    kind,
                }
            })
            .collect();
        Ok(out)
    }

    pub fn create_repo(
        &self,
        acc: &GitAccountRecord,
        input: &CreateRemoteRepoInput,
    ) -> Result<CreatedRemoteRepo, GitForgeError> {
        let mut payload_map = serde_json::Map::new();
        payload_map.insert(
            "name".to_string(),
            Value::String(input.name.trim().to_string()),
        );
        if !input.description.trim().is_empty() {
            payload_map.insert(
                "description".to_string(),
                Value::String(input.description.trim().to_string()),
            );
        }
        payload_map.insert(
            "visibility".to_string(),
            Value::String(if input.private { "private" } else { "public" }.to_string()),
        );
        payload_map.insert(
            "initialize_with_readme".to_string(),
            Value::Bool(input.auto_init),
        );
        let ns = input.namespace.trim();
        if !ns.is_empty() {
            let ns_id = ns.parse::<i64>().map_err(|_| {
                GitForgeError::InvalidInput(format!("invalid GitLab namespace_id '{ns}'"))
            })?;
            payload_map.insert("namespace_id".to_string(), Value::Number(ns_id.into()));
        }
        let payload = serde_json::to_vec(&Value::Object(payload_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let (proj, _, _): (GlProject, _, _) =
            self.do_json(acc, "POST", "/projects", "", Some(payload), ACTION_TIMEOUT)?;
        Ok(CreatedRemoteRepo {
            full_name: proj.path_with_namespace,
            default_branch: proj.default_branch,
            web_url: proj.web_url,
            clone_url: proj.http_url_to_repo,
            private: proj.visibility == "private" || proj.visibility == "internal",
            watched_repo: None,
        })
    }

    pub fn list_open_prs(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        etag: &str,
    ) -> Result<OpenPRsResult, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let path = format!(
            "/projects/{project_path}/merge_requests?state=opened&order_by=updated_at&sort=desc&per_page=50"
        );
        let resp = self.send_raw(acc, "GET", &path, etag, None, LIST_TIMEOUT)?;
        let resp_etag = resp
            .header("etag")
            .map(ToString::to_string)
            .unwrap_or_else(|| etag.to_string());
        if resp.status == 304 {
            return Ok(OpenPRsResult {
                not_modified: true,
                etag: resp_etag,
                prs: Vec::new(),
            });
        }

        let mrs: Vec<GlMergeRequest> = decode_json(&resp.body, &acc.token)?;
        let pipelines_by_sha = if mrs
            .iter()
            .any(|mr| mr.head_pipeline.is_none() && mr.pipeline.is_none())
        {
            self.fetch_repo_pipelines_by_sha(acc, &project_path)
        } else {
            HashMap::new()
        };

        let mut summaries = Vec::with_capacity(mrs.len());
        let mut pipeline_ids = Vec::with_capacity(mrs.len());
        for mr in &mrs {
            let mut summary = to_gitlab_pr_summary(acc, repo, mr);
            let pl_id = apply_gitlab_pipeline_to_summary(&mut summary, mr, &pipelines_by_sha);
            summaries.push(summary);
            pipeline_ids.push(pl_id);
        }
        self.enrich_gitlab_summaries_with_stages(acc, &project_path, &mut summaries, &pipeline_ids);
        Ok(OpenPRsResult {
            not_modified: false,
            etag: resp_etag,
            prs: summaries,
        })
    }

    pub fn list_merged_prs(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
    ) -> Result<Vec<PullRequestSummary>, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let path = format!(
            "/projects/{project_path}/merge_requests?state=merged&order_by=updated_at&sort=desc&per_page=20"
        );
        let (mrs, _headers, _status): (Vec<GlMergeRequest>, _, _) =
            self.do_json(acc, "GET", &path, "", None, LIST_TIMEOUT)?;
        let pipelines_by_sha = if mrs.is_empty() {
            HashMap::new()
        } else {
            self.fetch_repo_pipelines_by_sha(acc, &project_path)
        };

        let mut summaries = Vec::with_capacity(mrs.len());
        let mut pipeline_ids = Vec::with_capacity(mrs.len());
        for mr in &mrs {
            let mut summary = to_gitlab_pr_summary(acc, repo, mr);
            let pl_id = apply_gitlab_pipeline_to_summary(&mut summary, mr, &pipelines_by_sha);
            summaries.push(summary);
            pipeline_ids.push(pl_id);
        }
        self.enrich_gitlab_summaries_with_stages(acc, &project_path, &mut summaries, &pipeline_ids);
        Ok(summaries)
    }

    pub fn get_pr_summary(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
    ) -> Result<PullRequestSummary, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let path = format!("/projects/{project_path}/merge_requests/{number}");
        let (mr, _headers, _status): (GlMergeRequest, _, _) =
            self.do_json(acc, "GET", &path, "", None, LIST_TIMEOUT)?;
        let mut summary = to_gitlab_pr_summary(acc, repo, &mr);
        let empty = HashMap::new();
        let _ = apply_gitlab_pipeline_to_summary(&mut summary, &mr, &empty);
        Ok(summary)
    }

    pub fn get_pr_detail(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
    ) -> Result<PRDetailBundle, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let mr_path = format!("/projects/{project_path}/merge_requests/{number}");
        let (mr, _headers, _status): (GlMergeRequest, _, _) =
            self.do_json(acc, "GET", &mr_path, "", None, ACTION_TIMEOUT)?;

        let commits_path =
            format!("/projects/{project_path}/merge_requests/{number}/commits?per_page=100");
        let gl_commits: Vec<GlCommit> = self
            .do_json(acc, "GET", &commits_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .unwrap_or_default();

        let diffs_path = format!("/projects/{project_path}/merge_requests/{number}/diffs");
        let gl_diffs: Vec<GlDiffFile> = self
            .do_json(acc, "GET", &diffs_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .unwrap_or_default();

        let mr_head_sha = mr
            .diff_refs
            .as_ref()
            .map(|r| r.head_sha.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| mr.sha.trim())
            .to_string();

        let (comments, review_threads) = match self.fetch_mr_discussions(acc, &project_path, number)
        {
            Ok(discussions) => partition_gitlab_discussions(discussions, &mr_head_sha),
            Err(_) => {
                let notes_path = format!(
                    "/projects/{project_path}/merge_requests/{number}/notes?sort=asc&per_page=100"
                );
                let gl_notes: Vec<GlNote> = self
                    .do_json(acc, "GET", &notes_path, "", None, ACTION_TIMEOUT)
                    .map(|(v, _, _)| v)
                    .unwrap_or_default();
                let general = gl_notes
                    .into_iter()
                    .filter(|n| !n.system)
                    .map(gl_note_to_comment)
                    .collect();
                (general, Vec::new())
            }
        };

        let diff_refs = mr.diff_refs.as_ref().and_then(|refs| {
            let base_sha = refs.base_sha.trim().to_string();
            let start_sha = refs.start_sha.trim().to_string();
            let raw_head_sha = refs.head_sha.trim();
            if base_sha.is_empty() && start_sha.is_empty() && raw_head_sha.is_empty() {
                None
            } else {
                let head_sha = if raw_head_sha.is_empty() {
                    mr.sha.trim().to_string()
                } else {
                    raw_head_sha.to_string()
                };
                Some(PullRequestDiffRefs {
                    base_sha,
                    start_sha,
                    head_sha,
                })
            }
        });

        let approvals_path = format!("/projects/{project_path}/merge_requests/{number}/approvals");
        let gl_approvals: Option<GlApprovalsResponse> = self
            .do_json(acc, "GET", &approvals_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .ok();

        let mut summary = to_gitlab_pr_summary(acc, repo, &mr);
        let pipelines_by_sha = if mr.head_pipeline.is_none() && mr.pipeline.is_none() {
            self.fetch_repo_pipelines_by_sha(acc, &project_path)
        } else {
            HashMap::new()
        };
        let pipeline_id = apply_gitlab_pipeline_to_summary(&mut summary, &mr, &pipelines_by_sha);

        let mut checks = Vec::new();
        if pipeline_id > 0 {
            let jobs_path =
                format!("/projects/{project_path}/pipelines/{pipeline_id}/jobs?per_page=100");
            if let Ok((jobs, _, _)) =
                self.do_json::<Vec<GlPipelineJob>>(acc, "GET", &jobs_path, "", None, ACTION_TIMEOUT)
            {
                summary.pipeline_stages = aggregate_gitlab_stages(&jobs);
                for job in jobs {
                    checks.push(PullRequestCheck {
                        name: job.name,
                        stage: job.stage,
                        status: map_gitlab_pipeline_status(&job.status),
                        raw_status: job.status,
                        web_url: job.web_url,
                    });
                }
            }
        }
        if checks.is_empty()
            && let Some(pl) = mr.head_pipeline.as_ref().or(mr.pipeline.as_ref())
        {
            checks.push(PullRequestCheck {
                name: format!("Pipeline #{}", pl.id),
                stage: String::new(),
                status: map_gitlab_pipeline_status(&pl.status),
                raw_status: pl.status.clone(),
                web_url: pl.web_url.clone(),
            });
        }

        let commits: Vec<PullRequestCommit> = gl_commits
            .into_iter()
            .map(|c| {
                let short_sha = if !c.short_id.trim().is_empty() {
                    c.short_id
                } else {
                    c.id.chars().take(7).collect()
                };
                let message = if !c.message.trim().is_empty() {
                    c.message
                } else {
                    c.title
                };
                let author_name = if !c.author_name.trim().is_empty() {
                    c.author_name
                } else {
                    c.committer_name
                };
                let created_at = parse_ts(&c.authored_date)
                    .or_else(|| parse_ts(&c.committed_date))
                    .or_else(|| parse_ts(&c.created_at))
                    .unwrap_or(0);
                PullRequestCommit {
                    sha: c.id,
                    short_sha,
                    message,
                    author_name,
                    author_username: String::new(),
                    created_at,
                }
            })
            .collect();

        let (approved_count, approved_by_me) = match gl_approvals {
            Some(ap) => {
                let my_user = acc.username.trim().to_ascii_lowercase();
                let count = ap.approved_by.len();
                let by_me = !my_user.is_empty()
                    && ap
                        .approved_by
                        .iter()
                        .any(|entry| entry.user.username.trim().eq_ignore_ascii_case(&my_user));
                (count, by_me)
            }
            None => (0, false),
        };

        let diff_truncated = gl_diffs.len() > MAX_PR_FILES;
        let mut files = Vec::new();
        let mut file_patches: HashMap<String, SessionFileDiff> = HashMap::new();
        let mut total_additions = 0_usize;
        let mut total_deletions = 0_usize;

        for df in gl_diffs.into_iter().take(MAX_PR_FILES) {
            let status = if df.new_file {
                DiffFileStatus::Added
            } else if df.deleted_file {
                DiffFileStatus::Deleted
            } else if df.renamed_file {
                DiffFileStatus::Renamed
            } else {
                DiffFileStatus::Modified
            };
            let path = if !df.new_path.trim().is_empty() {
                df.new_path.clone()
            } else {
                df.old_path.clone()
            };
            let is_binary =
                df.diff.contains("Binary files ") || df.diff.contains("GIT binary patch");
            let mut parsed =
                parse_pr_unified_patch(&path, &df.old_path, status, &df.diff, is_binary);
            if df.too_large || df.collapsed {
                parsed.truncated = true;
            }
            total_additions = total_additions.saturating_add(parsed.additions);
            total_deletions = total_deletions.saturating_add(parsed.deletions);
            files.push(DiffFileSummary {
                path: path.clone(),
                old_path: df.old_path,
                status,
                additions: parsed.additions,
                deletions: parsed.deletions,
                is_binary: parsed.is_binary,
                touched_by_task: false,
                ..DiffFileSummary::default()
            });
            file_patches.insert(path, parsed);
        }

        let can_delete_source_branch = mr.source_project_id == 0
            || mr.target_project_id == 0
            || mr.source_project_id == mr.target_project_id;
        let total_files = files.len();
        let comments_count = comments.len();

        let detail = PullRequestDetail {
            summary,
            body: mr.description,
            approved_count,
            approved_by_me,
            comments_count,
            commits,
            comments,
            checks,
            files,
            diff_truncated,
            total_files,
            total_additions,
            total_deletions,
            allowed_merge_methods: vec!["merge".to_string(), "squash".to_string()],
            can_delete_source_branch,
            parent_pr: None,
            sibling_cherry_picks: Vec::new(),
            diff_refs,
            review_threads,
        };
        Ok(PRDetailBundle {
            detail,
            file_patches,
        })
    }

    pub fn post_comment(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        body: &str,
    ) -> Result<(), GitForgeError> {
        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "comment body is required".to_string(),
            ));
        }
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let path = format!("/projects/{project_path}/merge_requests/{number}/notes");
        let payload = serde_json::to_vec(&json!({ "body": trimmed }))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let _ = self.send_raw(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(())
    }

    pub fn submit_review(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        input: &PRReviewInput,
    ) -> Result<PRReviewSubmitResult, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let action = input.action.trim().to_ascii_lowercase();
        let body = input.body.trim();
        let has_inline = !input.comments.is_empty();

        match action.as_str() {
            "approve" => {}
            "request_changes" => {
                if body.is_empty() && !has_inline {
                    return Err(GitForgeError::InvalidInput(
                        "review body is required for request_changes".to_string(),
                    ));
                }
            }
            "comment" => {
                if body.is_empty() && !has_inline {
                    return Err(GitForgeError::InvalidInput(
                        "comment body is required".to_string(),
                    ));
                }
            }
            _ => {
                return Err(GitForgeError::InvalidInput(format!(
                    "unsupported review action '{}'",
                    input.action
                )));
            }
        }

        let mut submitted_comment_ids = Vec::new();
        let mut failed_comment_ids = Vec::new();
        let mut failure_messages = Vec::new();
        let mut first_inline_err: Option<GitForgeError> = None;

        if has_inline {
            let mr_path = format!("/projects/{project_path}/merge_requests/{number}");
            let (mr, _, _): (GlMergeRequest, _, _) =
                self.do_json(acc, "GET", &mr_path, "", None, ACTION_TIMEOUT)?;
            let refs = mr.diff_refs.ok_or_else(|| {
                GitForgeError::Conflict(
                    "merge request diff_refs are missing; cannot post inline comments".to_string(),
                )
            })?;
            let base_sha = refs.base_sha.trim();
            let start_sha = refs.start_sha.trim();
            let head_sha = {
                let ref_head = refs.head_sha.trim();
                if !ref_head.is_empty() {
                    ref_head
                } else if let Some(input_head) = input
                    .commit_sha
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    input_head
                } else {
                    mr.sha.trim()
                }
            };
            if base_sha.is_empty() || start_sha.is_empty() || head_sha.is_empty() {
                return Err(GitForgeError::Conflict(
                    "merge request diff_refs are incomplete; cannot post inline comments"
                        .to_string(),
                ));
            }

            let discussions_path =
                format!("/projects/{project_path}/merge_requests/{number}/discussions");
            for comment in &input.comments {
                let comment_id = if !comment.id.trim().is_empty() {
                    comment.id.trim().to_string()
                } else {
                    format!("{}:{}", comment.file_path.trim(), comment.line)
                };
                let c_body = comment.body.trim();
                let new_path = if !comment.file_path.trim().is_empty() {
                    comment.file_path.trim()
                } else {
                    comment.old_path.trim()
                };
                let old_path = if comment.old_path.trim().is_empty() {
                    new_path
                } else {
                    comment.old_path.trim()
                };
                if c_body.is_empty() || new_path.is_empty() || comment.line == 0 {
                    failed_comment_ids.push(comment_id.clone());
                    failure_messages.push(format!("invalid inline comment '{comment_id}'"));
                    continue;
                }

                let mut position = serde_json::Map::new();
                position.insert(
                    "position_type".to_string(),
                    Value::String("text".to_string()),
                );
                position.insert("base_sha".to_string(), Value::String(base_sha.to_string()));
                position.insert(
                    "start_sha".to_string(),
                    Value::String(start_sha.to_string()),
                );
                position.insert("head_sha".to_string(), Value::String(head_sha.to_string()));
                position.insert("old_path".to_string(), Value::String(old_path.to_string()));
                position.insert("new_path".to_string(), Value::String(new_path.to_string()));
                match comment.side {
                    ReviewLineSide::Old => {
                        position.insert("old_line".to_string(), Value::Number(comment.line.into()));
                    }
                    ReviewLineSide::New => {
                        position.insert("new_line".to_string(), Value::Number(comment.line.into()));
                    }
                }

                let payload = match serde_json::to_vec(&json!({
                    "body": c_body,
                    "position": Value::Object(position),
                })) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        failed_comment_ids.push(comment_id.clone());
                        failure_messages.push(format!("{comment_id}: {e}"));
                        continue;
                    }
                };

                match self.send_raw(
                    acc,
                    "POST",
                    &discussions_path,
                    "",
                    Some(payload),
                    ACTION_TIMEOUT,
                ) {
                    Ok(_) => submitted_comment_ids.push(comment_id),
                    Err(err) => {
                        let scrubbed = err.scrub_secret(&acc.token);
                        failure_messages.push(format!("{comment_id}: {scrubbed}"));
                        if first_inline_err.is_none() {
                            first_inline_err = Some(scrubbed);
                        }
                        failed_comment_ids.push(comment_id);
                    }
                }
            }
        }

        let mut verdict_ok = true;
        match action.as_str() {
            "approve" => {
                let path = format!("/projects/{project_path}/merge_requests/{number}/approve");
                match self.send_raw(acc, "POST", &path, "", None, ACTION_TIMEOUT) {
                    Ok(_) => {
                        if !body.is_empty()
                            && let Err(err) = self.post_comment(acc, repo, number, body)
                        {
                            failure_messages.push(format!(
                                "summary comment failed after approval: {}",
                                err.scrub_secret(&acc.token)
                            ));
                        }
                    }
                    Err(err) => {
                        let scrubbed = err.scrub_secret(&acc.token);
                        if submitted_comment_ids.is_empty() {
                            return Err(scrubbed);
                        }
                        verdict_ok = false;
                        failure_messages.push(format!("approve failed: {scrubbed}"));
                    }
                }
            }
            "request_changes" => {
                let effective_body = if !body.is_empty() {
                    Some(body)
                } else if !submitted_comment_ids.is_empty() {
                    Some("See inline review comments.")
                } else {
                    None
                };
                if let Some(text) = effective_body {
                    let formatted = format!("{GITLAB_REQUEST_CHANGES_PREFIX}{text}");
                    if let Err(err) = self.post_comment(acc, repo, number, &formatted) {
                        let scrubbed = err.scrub_secret(&acc.token);
                        if submitted_comment_ids.is_empty() {
                            return Err(scrubbed);
                        }
                        verdict_ok = false;
                        failure_messages.push(format!("request_changes failed: {scrubbed}"));
                    }
                } else {
                    verdict_ok = false;
                }
            }
            "comment" => {
                if !body.is_empty() {
                    if let Err(err) = self.post_comment(acc, repo, number, body) {
                        let scrubbed = err.scrub_secret(&acc.token);
                        if submitted_comment_ids.is_empty() {
                            return Err(scrubbed);
                        }
                        verdict_ok = false;
                        failure_messages.push(format!("summary comment failed: {scrubbed}"));
                    }
                } else if submitted_comment_ids.is_empty() && !failed_comment_ids.is_empty() {
                    if let Some(err) = first_inline_err
                        && matches!(
                            err,
                            GitForgeError::Unauthorized(_)
                                | GitForgeError::Forbidden(_)
                                | GitForgeError::RateLimited { .. }
                        )
                    {
                        return Err(err);
                    }
                    verdict_ok = false;
                }
            }
            _ => unreachable!("action already validated"),
        }

        let ok = verdict_ok && failed_comment_ids.is_empty();
        let warning = failure_messages.join("; ");
        Ok(PRReviewSubmitResult {
            ok,
            submitted_comment_ids,
            failed_comment_ids,
            folded_out_of_diff_count: 0,
            warning,
        })
    }

    pub fn reply_review_thread(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        thread_id: &str,
        body: &str,
    ) -> Result<(), GitForgeError> {
        let trimmed_thread = thread_id.trim();
        if trimmed_thread.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "thread_id is required".to_string(),
            ));
        }
        let trimmed_body = body.trim();
        if trimmed_body.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "reply body is required".to_string(),
            ));
        }
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let encoded_id = url_encode_path_segment(trimmed_thread);
        let path = format!(
            "/projects/{project_path}/merge_requests/{number}/discussions/{encoded_id}/notes"
        );
        let payload = serde_json::to_vec(&json!({ "body": trimmed_body }))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let _ = self.send_raw(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(())
    }

    pub fn resolve_review_thread(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        thread_id: &str,
        resolved: bool,
    ) -> Result<(), GitForgeError> {
        let trimmed_thread = thread_id.trim();
        if trimmed_thread.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "thread_id is required".to_string(),
            ));
        }
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let encoded_id = url_encode_path_segment(trimmed_thread);
        let path =
            format!("/projects/{project_path}/merge_requests/{number}/discussions/{encoded_id}");
        let payload = serde_json::to_vec(&json!({ "resolved": resolved }))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let _ = self.send_raw(acc, "PUT", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(())
    }

    fn fetch_mr_discussions(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        number: i64,
    ) -> Result<Vec<GlDiscussion>, GitForgeError> {
        let mut next_path =
            format!("/projects/{project_path}/merge_requests/{number}/discussions?per_page=100");
        let mut all = Vec::new();
        for page_idx in 0..MAX_PAGINATION_PAGES {
            if next_path.is_empty() {
                break;
            }
            let (page, headers, _status): (Vec<GlDiscussion>, _, _) =
                match self.do_json(acc, "GET", &next_path, "", None, ACTION_TIMEOUT) {
                    Ok(res) => res,
                    Err(err) => {
                        if page_idx == 0 {
                            return Err(err);
                        }
                        break;
                    }
                };
            all.extend(page);
            next_path = match next_gitlab_page(self.api_base_url(acc), &next_path, &headers) {
                Ok(next) => next,
                Err(_) => break,
            };
        }
        Ok(all)
    }

    pub fn create_pr(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        input: &PRCreateInput,
    ) -> Result<PRCreateResult, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let path = format!("/projects/{project_path}/merge_requests");
        let raw_title = input.title.trim();
        let title = if input.draft && !raw_title.to_ascii_lowercase().starts_with("draft:") {
            format!("Draft: {raw_title}")
        } else {
            raw_title.to_string()
        };

        let mut payload_map = serde_json::Map::new();
        payload_map.insert("title".to_string(), Value::String(title));
        payload_map.insert("description".to_string(), Value::String(input.body.clone()));
        payload_map.insert(
            "source_branch".to_string(),
            Value::String(input.head_branch.trim().to_string()),
        );
        payload_map.insert(
            "target_branch".to_string(),
            Value::String(input.base_branch.trim().to_string()),
        );
        let payload = serde_json::to_vec(&Value::Object(payload_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let (mr, _, _) =
            self.do_json::<GlMergeRequest>(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(PRCreateResult {
            number: mr.iid,
            title: mr.title,
            html_url: mr.web_url,
            head_branch: if mr.source_branch.is_empty() {
                input.head_branch.trim().to_string()
            } else {
                mr.source_branch
            },
            base_branch: if mr.target_branch.is_empty() {
                input.base_branch.trim().to_string()
            } else {
                mr.target_branch
            },
            draft: mr.draft || mr.work_in_progress || input.draft,
        })
    }

    pub fn merge_pr(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        input: &PRMergeInput,
    ) -> Result<PRMergeResult, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let method = input.method.trim().to_ascii_lowercase();
        if !matches!(method.as_str(), "" | "merge" | "squash") {
            return Err(GitForgeError::InvalidInput(format!(
                "GitLab does not support merge method '{method}'"
            )));
        }
        let squash = method == "squash";
        let mut payload_map = serde_json::Map::new();
        payload_map.insert("squash".to_string(), Value::Bool(squash));
        payload_map.insert(
            "should_remove_source_branch".to_string(),
            Value::Bool(input.delete_branch),
        );
        if !input.head_sha.trim().is_empty() {
            payload_map.insert(
                "sha".to_string(),
                Value::String(input.head_sha.trim().to_string()),
            );
        }
        if !input.commit_message.trim().is_empty() {
            let key = if squash {
                "squash_commit_message"
            } else {
                "merge_commit_message"
            };
            payload_map.insert(
                key.to_string(),
                Value::String(input.commit_message.trim().to_string()),
            );
        }
        let payload = serde_json::to_vec(&Value::Object(payload_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let path = format!("/projects/{project_path}/merge_requests/{number}/merge");
        let (mr, _, _): (GlMergeRequest, _, _) =
            self.do_json(acc, "PUT", &path, "", Some(payload), ACTION_TIMEOUT)?;
        let sha = if !mr.merge_commit_sha.trim().is_empty() {
            mr.merge_commit_sha
        } else if !mr.squash_commit_sha.trim().is_empty() {
            mr.squash_commit_sha
        } else {
            mr.sha
        };
        Ok(PRMergeResult {
            merged: mr.state.eq_ignore_ascii_case("merged"),
            sha,
            message: "Merged on GitLab".to_string(),
            deleted_branch: input.delete_branch,
            warning: String::new(),
        })
    }

    pub fn list_branches(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        query: &str,
    ) -> Result<Vec<RepoBranch>, GitForgeError> {
        let project_path = escape_gitlab_project_path(&repo.full_name)?;
        let trimmed_q = query.trim();
        let mut path = format!("/projects/{project_path}/repository/branches?per_page=100");
        if !trimmed_q.is_empty() {
            path.push_str("&search=");
            path.push_str(&url_encode_query_value(trimmed_q));
        }
        let (raw_branches, _, _): (Vec<GlBranch>, _, _) =
            self.do_json(acc, "GET", &path, "", None, LIST_TIMEOUT)?;

        let mut branches: Vec<RepoBranch> = raw_branches
            .into_iter()
            .filter(|b| !b.name.trim().is_empty())
            .map(|b| RepoBranch {
                name: b.name,
                default: b.default,
                protected: b.protected,
            })
            .collect();
        if trimmed_q.is_empty() {
            branches.sort_by(|a, b| {
                b.default.cmp(&a.default).then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
            });
        }
        Ok(branches)
    }

    /// Cherry-picks a merged GitLab MR onto `input.target_branch`, optionally creating a new MR
    /// and rolling back the temporary branch on any failure.
    pub fn cherry_pick_pr(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        input: &PRCherryPickInput,
    ) -> Result<PRCherryPickResult, GitForgeError> {
        let target_branch = input.target_branch.trim();
        if target_branch.is_empty() {
            return Err(GitForgeError::InvalidInput(
                "targetBranch is required".to_string(),
            ));
        }
        let project_path = escape_gitlab_project_path(&repo.full_name)?;

        let mr_path = format!("/projects/{project_path}/merge_requests/{number}");
        let (mr, _, _): (GlMergeRequest, _, _) =
            self.do_json(acc, "GET", &mr_path, "", None, ACTION_TIMEOUT)?;
        if !mr.state.eq_ignore_ascii_case("merged") {
            return Err(GitForgeError::Conflict(format!(
                "merge request !{number} must be merged before cherry-picking (current state: {})",
                mr.state
            )));
        }
        if target_branch == mr.target_branch.trim() {
            return Err(GitForgeError::InvalidInput(format!(
                "merge request !{number} was already merged into '{target_branch}'"
            )));
        }

        let commit_sha = self.resolve_cherry_pick_commit_sha(acc, &project_path, number, &mr)?;
        let short_sha8: String = commit_sha.chars().take(8).collect();

        if !input.create_merge_request {
            let picked = self.execute_gitlab_cherry_pick(
                acc,
                &project_path,
                &commit_sha,
                target_branch,
                &input.message,
            )?;
            return Ok(PRCherryPickResult {
                cherry_picked: true,
                target_branch: target_branch.to_string(),
                branch_name: String::new(),
                commit_sha: picked.id,
                commit_web_url: picked.web_url,
                merge_request_number: 0,
                merge_request_web_url: String::new(),
                message: format!("Cherry-picked !{number} onto {target_branch}"),
            });
        }

        let temp_branch =
            self.create_cherry_pick_temp_branch(acc, &project_path, &short_sha8, target_branch)?;

        let picked = match self.execute_gitlab_cherry_pick(
            acc,
            &project_path,
            &commit_sha,
            &temp_branch,
            &input.message,
        ) {
            Ok(resp) => resp,
            Err(err) => {
                self.cleanup_temp_branch_best_effort(acc, &project_path, &temp_branch);
                return Err(err);
            }
        };

        let mr_title = if mr
            .title
            .trim()
            .to_ascii_lowercase()
            .starts_with("cherry-pick:")
        {
            mr.title.trim().to_string()
        } else {
            format!("Cherry-pick: {}", mr.title.trim())
        };
        let mr_desc = format!("Cherry-picked from !{number} ({short_sha8})");
        let create_mr_payload = serde_json::to_vec(&json!({
            "source_branch": temp_branch,
            "target_branch": target_branch,
            "title": mr_title,
            "description": mr_desc,
            "remove_source_branch": true,
        }))
        .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let create_mr_path = format!("/projects/{project_path}/merge_requests");
        let created_mr: GlMergeRequest = match self.do_json(
            acc,
            "POST",
            &create_mr_path,
            "",
            Some(create_mr_payload),
            ACTION_TIMEOUT,
        ) {
            Ok((created, _, _)) => created,
            Err(err) => {
                self.cleanup_temp_branch_best_effort(acc, &project_path, &temp_branch);
                return Err(err);
            }
        };

        Ok(PRCherryPickResult {
            cherry_picked: true,
            target_branch: target_branch.to_string(),
            branch_name: temp_branch,
            commit_sha: picked.id,
            commit_web_url: picked.web_url,
            merge_request_number: created_mr.iid,
            merge_request_web_url: created_mr.web_url,
            message: format!(
                "Created cherry-pick MR !{} targeting {target_branch}",
                created_mr.iid
            ),
        })
    }

    fn resolve_cherry_pick_commit_sha(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        number: i64,
        mr: &GlMergeRequest,
    ) -> Result<String, GitForgeError> {
        if !mr.merge_commit_sha.trim().is_empty() {
            return Ok(mr.merge_commit_sha.trim().to_string());
        }
        if !mr.squash_commit_sha.trim().is_empty() {
            return Ok(mr.squash_commit_sha.trim().to_string());
        }
        let commits_path =
            format!("/projects/{project_path}/merge_requests/{number}/commits?per_page=2");
        let (commits, _, _): (Vec<GlCommit>, _, _) =
            self.do_json(acc, "GET", &commits_path, "", None, ACTION_TIMEOUT)?;
        if commits.len() == 1 && !commits[0].id.trim().is_empty() {
            return Ok(commits[0].id.trim().to_string());
        }
        Err(GitForgeError::Conflict(
            "this fast-forward merge request has multiple commits and no single merge commit to cherry-pick"
                .to_string(),
        ))
    }

    fn create_cherry_pick_temp_branch(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        short_sha8: &str,
        target_branch: &str,
    ) -> Result<String, GitForgeError> {
        let primary = format!("cherry-pick-{short_sha8}");
        match self.create_branch(acc, project_path, &primary, target_branch) {
            Ok(()) => Ok(primary),
            Err(err) => {
                let lower = err.to_string().to_ascii_lowercase();
                if lower.contains("already exists") {
                    let fallback = format!("cherry-pick-{short_sha8}-{}", now_epoch_ms() / 1000);
                    self.create_branch(acc, project_path, &fallback, target_branch)?;
                    Ok(fallback)
                } else {
                    Err(err)
                }
            }
        }
    }

    fn create_branch(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        branch_name: &str,
        ref_name: &str,
    ) -> Result<(), GitForgeError> {
        let path = format!("/projects/{project_path}/repository/branches");
        let payload = serde_json::to_vec(&json!({
            "branch": branch_name,
            "ref": ref_name,
        }))
        .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let _ = self.send_raw(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(())
    }

    fn execute_gitlab_cherry_pick(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        commit_sha: &str,
        branch_name: &str,
        message: &str,
    ) -> Result<GlCherryPickCommitResponse, GitForgeError> {
        let path = format!(
            "/projects/{project_path}/repository/commits/{}/cherry_pick",
            url_encode_path_segment(commit_sha)
        );
        let mut map = serde_json::Map::new();
        map.insert("branch".to_string(), Value::String(branch_name.to_string()));
        if !message.trim().is_empty() {
            map.insert(
                "message".to_string(),
                Value::String(message.trim().to_string()),
            );
        }
        let payload = serde_json::to_vec(&Value::Object(map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let (resp, _, _): (GlCherryPickCommitResponse, _, _) =
            self.do_json(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(resp)
    }

    fn cleanup_temp_branch_best_effort(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        branch_name: &str,
    ) {
        let path = format!(
            "/projects/{project_path}/repository/branches/{}",
            url_encode_path_segment(branch_name)
        );
        let _ = self.send_raw(acc, "DELETE", &path, "", None, CLEANUP_TIMEOUT);
    }

    fn fetch_repo_pipelines_by_sha(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
    ) -> HashMap<String, GlPipeline> {
        let path = format!("/projects/{project_path}/pipelines?per_page=50");
        let Ok((pipelines, _, _)) =
            self.do_json::<Vec<GlPipeline>>(acc, "GET", &path, "", None, LIST_TIMEOUT)
        else {
            return HashMap::new();
        };
        let mut by_sha = HashMap::with_capacity(pipelines.len());
        for pl in pipelines {
            let sha = pl.sha.trim().to_string();
            if !sha.is_empty() && !by_sha.contains_key(&sha) {
                by_sha.insert(sha, pl);
            }
        }
        by_sha
    }

    fn enrich_gitlab_summaries_with_stages(
        &self,
        acc: &GitAccountRecord,
        project_path: &str,
        summaries: &mut [PullRequestSummary],
        pipeline_ids: &[i64],
    ) {
        let mut cache: HashMap<i64, Vec<PullRequestStage>> = HashMap::new();
        // Limit upstream job lookups per list call to keep self-hosted GitLab snappy.
        for (idx, &pl_id) in pipeline_ids.iter().enumerate().take(12) {
            if pl_id <= 0 {
                continue;
            }
            let stages = if let Some(cached) = cache.get(&pl_id) {
                cached.clone()
            } else {
                let jobs_path =
                    format!("/projects/{project_path}/pipelines/{pl_id}/jobs?per_page=100");
                let fetched = self
                    .do_json::<Vec<GlPipelineJob>>(acc, "GET", &jobs_path, "", None, LIST_TIMEOUT)
                    .map(|(jobs, _, _)| aggregate_gitlab_stages(&jobs))
                    .unwrap_or_default();
                cache.insert(pl_id, fetched.clone());
                fetched
            };
            if let Some(summary) = summaries.get_mut(idx) {
                summary.pipeline_stages = stages;
            }
        }
    }

    fn api_base_url(&self, acc: &GitAccountRecord) -> String {
        let base = if acc.base_url.trim().is_empty() {
            DEFAULT_GITLAB_BASE_URL
        } else {
            acc.base_url.trim()
        };
        let trimmed = base.trim_end_matches('/');
        if trimmed.ends_with("/api/v4") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/api/v4")
        }
    }

    fn do_json<T: DeserializeOwned>(
        &self,
        acc: &GitAccountRecord,
        method: &str,
        path_or_url: &str,
        etag: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(T, HashMap<String, String>, u16), GitForgeError> {
        let resp = self.send_raw(acc, method, path_or_url, etag, body, timeout)?;
        let parsed = decode_json(&resp.body, &acc.token)?;
        Ok((parsed, resp.headers, resp.status))
    }

    fn send_raw(
        &self,
        acc: &GitAccountRecord,
        method: &str,
        path_or_url: &str,
        etag: &str,
        body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<GitForgeHttpResponse, GitForgeError> {
        let api_base = self.api_base_url(acc);
        let target_url = resolve_same_origin_url(&api_base, path_or_url)
            .map_err(|e| GitForgeError::InvalidInput(redact_token(&e, &acc.token)))?;

        let mut headers = vec![("User-Agent".to_string(), GITFORGE_USER_AGENT.to_string())];
        if !acc.token.trim().is_empty() {
            headers.push(("PRIVATE-TOKEN".to_string(), acc.token.trim().to_string()));
        }
        if !etag.trim().is_empty() {
            headers.push(("If-None-Match".to_string(), etag.trim().to_string()));
        }
        if body.is_some() {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
        }

        let resp = self
            .transport
            .send(GitForgeHttpRequest {
                method: method.to_string(),
                url: target_url,
                headers,
                body,
                timeout,
            })
            .map_err(|err| err.scrub_secret(&acc.token))?;

        if (200..300).contains(&resp.status) || resp.status == 304 {
            return Ok(resp);
        }
        Err(classify_gitlab_error(&resp, &acc.token))
    }
}

fn decode_json<T: DeserializeOwned>(body: &[u8], secret: &str) -> Result<T, GitForgeError> {
    serde_json::from_slice(body).map_err(|err| {
        GitForgeError::Upstream(redact_token(
            &format!("gitforge: decode response: {err}"),
            secret,
        ))
    })
}

fn escape_gitlab_project_path(full_name: &str) -> Result<String, GitForgeError> {
    let clean = full_name.trim().trim_matches('/');
    if clean.is_empty() || !clean.contains('/') {
        return Err(GitForgeError::InvalidInput(format!(
            "invalid GitLab project path '{full_name}'"
        )));
    }
    Ok(url_encode_path_segment(clean))
}

fn classify_gitlab_error(resp: &GitForgeHttpResponse, secret: &str) -> GitForgeError {
    let slice = &resp.body[..resp.body.len().min(MAX_ERROR_BODY_BYTES)];
    let msg = extract_gitlab_error_message(slice, resp.status);
    let clean = redact_token(&msg, secret);
    let lower = clean.to_ascii_lowercase();

    match resp.status {
        401 => GitForgeError::Unauthorized(clean),
        403 => GitForgeError::Forbidden(clean),
        404 => GitForgeError::NotFound(clean),
        405 | 406 | 409 | 422 => GitForgeError::Conflict(clean),
        400 if lower.contains("conflict")
            || lower.contains("cannot cherry-pick")
            || lower.contains("could not cherry-pick")
            || lower.contains("failed to create") =>
        {
            GitForgeError::Conflict(clean)
        }
        429 => {
            let retry_after_secs = resp
                .header("retry-after")
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(60)
                .max(1);
            GitForgeError::RateLimited {
                retry_after_secs,
                message: clean,
            }
        }
        _ => GitForgeError::Upstream(format!("gitforge: gitlab http {}: {clean}", resp.status)),
    }
}

fn extract_gitlab_error_message(body: &[u8], status: u16) -> String {
    if let Ok(val) = serde_json::from_slice::<Value>(body) {
        if let Some(msg) = val.get("message") {
            if let Some(s) = msg.as_str()
                && !s.trim().is_empty()
            {
                return s.trim().to_string();
            }
            if let Some(arr) = msg.as_array() {
                let joined: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::trim))
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if !joined.is_empty() {
                    return joined.join("; ");
                }
            }
            if msg.is_object() {
                return msg.to_string();
            }
        }
        if let Some(desc) = val.get("error_description").and_then(Value::as_str)
            && !desc.trim().is_empty()
        {
            return desc.trim().to_string();
        }
        if let Some(err) = val.get("error").and_then(Value::as_str)
            && !err.trim().is_empty()
        {
            return err.trim().to_string();
        }
    }
    let raw = String::from_utf8_lossy(body).trim().to_string();
    if !raw.is_empty() {
        if let Some(summary) = summarize_html_error(&raw, status) {
            return summary;
        }
        return raw;
    }
    format!("GitLab API error (HTTP {status})")
}

fn summarize_html_error(raw: &str, status: u16) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if !lower.contains("<!doctype html") && !lower.contains("<html") {
        return None;
    }
    let title = extract_html_tag_text(raw, &lower, "title");
    let request_id = extract_gitlab_request_id(raw, &lower);
    let base = title
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("GitLab server error (HTTP {status})"));
    if let Some(req_id) = request_id {
        Some(format!("{base} (Request ID: {req_id})"))
    } else {
        Some(base)
    }
}

fn extract_html_tag_text(raw: &str, lower: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start_idx = lower.find(&open)?;
    let after_open = raw.get(start_idx..)?;
    let gt_rel = after_open.find('>')?;
    let content_start = start_idx + gt_rel + 1;
    let end_rel = lower.get(content_start..)?.find(&close)?;
    let inner = raw.get(content_start..content_start + end_rel)?;
    let collapsed = inner.split_whitespace().collect::<Vec<_>>().join(" ");
    (!collapsed.is_empty()).then_some(collapsed)
}

fn extract_gitlab_request_id(raw: &str, lower: &str) -> Option<String> {
    let marker = "request id:";
    let idx = lower.find(marker)?;
    let rest = raw.get(idx + marker.len()..)?;
    let rest_lower = rest.to_ascii_lowercase();
    if let Some(code_start_rel) = rest_lower.find("<code") {
        let after_code = rest.get(code_start_rel..)?;
        if let Some(gt_rel) = after_code.find('>') {
            let val_start = code_start_rel + gt_rel + 1;
            if let Some(val_end_rel) = rest_lower.get(val_start..)?.find("</code>") {
                let id = rest.get(val_start..val_start + val_end_rel)?.trim();
                if !id.is_empty() && id.len() <= 128 {
                    return Some(id.to_string());
                }
            }
        }
    }
    let id = rest
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == '<')
        .next()?
        .trim();
    (!id.is_empty() && id.len() <= 128).then_some(id.to_string())
}

fn next_gitlab_page(
    api_base: String,
    current_path: &str,
    headers: &HashMap<String, String>,
) -> Result<String, String> {
    if let Some(next_page) = headers.get("x-next-page").map(|s| s.trim())
        && !next_page.is_empty()
        && next_page != "0"
    {
        let resolved = resolve_same_origin_url(&api_base, current_path)?;
        let mut parsed = Url::parse(&resolved).map_err(|e| e.to_string())?;
        let pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| k != "page")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        {
            let mut serializer = parsed.query_pairs_mut();
            serializer.clear();
            for (k, v) in pairs {
                serializer.append_pair(&k, &v);
            }
            serializer.append_pair("page", next_page);
        }
        return Ok(parsed.to_string());
    }

    if let Some(link) = headers.get("link") {
        let next = parse_next_link(link);
        if !next.is_empty() {
            return pin_same_host_link_to_origin(&api_base, &next);
        }
    }
    Ok(String::new())
}

fn pin_same_host_link_to_origin(api_base: &str, link: &str) -> Result<String, String> {
    let base = Url::parse(api_base).map_err(|e| format!("invalid base URL: {e}"))?;
    let mut target = Url::parse(link).map_err(|e| format!("invalid Link URL: {e}"))?;
    if !target.username().is_empty() || target.password().is_some() {
        return Err("userinfo in Link header URL is not allowed".to_string());
    }
    let base_host = base.host_str().unwrap_or("");
    let target_host = target.host_str().unwrap_or("");
    if !base_host.eq_ignore_ascii_case(target_host) {
        return Err(format!("cross-origin pagination link '{link}' is blocked"));
    }
    // Pin scheme/port to configured base origin so reverse-proxied self-hosted GitLab
    // advertising http:// in Link headers never downgrades an https:// origin.
    let _ = target.set_scheme(base.scheme());
    let _ = target.set_port(base.port());
    Ok(target.to_string())
}

fn parse_next_link(header: &str) -> String {
    for part in header.split(',') {
        let trimmed = part.trim();
        let Some((url_part, params)) = trimmed.split_once(';') else {
            continue;
        };
        if params.to_ascii_lowercase().contains("rel=\"next\"") {
            let cleaned = url_part
                .trim()
                .trim_start_matches('<')
                .trim_end_matches('>');
            if !cleaned.is_empty() {
                return cleaned.to_string();
            }
        }
    }
    String::new()
}

fn to_gitlab_pr_summary(
    acc: &GitAccountRecord,
    repo: &WatchedRepo,
    mr: &GlMergeRequest,
) -> PullRequestSummary {
    let state = match mr.state.trim().to_ascii_lowercase().as_str() {
        "opened" => "open".to_string(),
        "merged" => "merged".to_string(),
        _ => "closed".to_string(),
    };
    let head_sha = if let Some(refs) = &mr.diff_refs
        && !refs.head_sha.trim().is_empty()
    {
        refs.head_sha.clone()
    } else {
        mr.sha.clone()
    };
    let merge_commit_sha = if !mr.merge_commit_sha.trim().is_empty() {
        mr.merge_commit_sha.clone()
    } else {
        mr.squash_commit_sha.clone()
    };
    let draft = mr.draft
        || mr.work_in_progress
        || mr.title.trim_start().starts_with("Draft:")
        || mr.title.trim_start().starts_with("WIP:");
    let cherry_pick_of_number = extract_cherry_pick_parent_number(
        GitProvider::Gitlab,
        &mr.title,
        &mr.description,
        &mr.source_branch,
        mr.iid,
    );

    PullRequestSummary {
        id: format!("{}#{}", repo.id, mr.iid),
        watched_repo_id: repo.id.clone(),
        account_id: acc.id.clone(),
        provider: GitProvider::Gitlab,
        repo_full_name: repo.full_name.clone(),
        number: mr.iid,
        title: mr.title.clone(),
        state,
        draft,
        author: mr.author.username.clone(),
        author_avatar: mr.author.avatar_url.clone(),
        source_branch: mr.source_branch.clone(),
        target_branch: mr.target_branch.clone(),
        head_sha,
        merge_commit_sha,
        ci_status: String::new(),
        pipeline_status: String::new(),
        pipeline_stages: Vec::new(),
        mergeable: map_gitlab_mergeable(mr),
        web_url: mr.web_url.clone(),
        created_at: parse_ts(&mr.created_at).unwrap_or(0),
        updated_at: parse_ts(&mr.updated_at).unwrap_or(0),
        merged_at: mr.merged_at.as_deref().and_then(parse_ts),
        cherry_pick_of_number,
        cherry_picks: Vec::new(),
        is_context_parent: false,
    }
}

fn apply_gitlab_pipeline_to_summary(
    summary: &mut PullRequestSummary,
    mr: &GlMergeRequest,
    pipelines_by_sha: &HashMap<String, GlPipeline>,
) -> i64 {
    let preferred_sha = if summary.state == "merged" && !summary.merge_commit_sha.trim().is_empty()
    {
        summary.merge_commit_sha.trim()
    } else {
        summary.head_sha.trim()
    };
    let chosen = pipelines_by_sha
        .get(preferred_sha)
        .or(mr.head_pipeline.as_ref())
        .or(mr.pipeline.as_ref());

    if let Some(pl) = chosen {
        summary.ci_status = map_gitlab_pipeline_status(&pl.status);
        summary.pipeline_status = pl.status.clone();
        pl.id
    } else {
        0
    }
}

fn aggregate_gitlab_stages(jobs: &[GlPipelineJob]) -> Vec<PullRequestStage> {
    let mut order: Vec<String> = Vec::new();
    let mut by_stage: HashMap<String, Vec<&GlPipelineJob>> = HashMap::new();
    for job in jobs {
        let stage_name = job.stage.trim();
        if stage_name.is_empty() {
            continue;
        }
        let key = stage_name.to_string();
        if !by_stage.contains_key(&key) {
            order.push(key.clone());
        }
        by_stage.entry(key).or_default().push(job);
    }

    order
        .into_iter()
        .map(|stage| {
            let items = &by_stage[&stage];
            let mut has_failed = false;
            let mut has_pending = false;
            let mut has_success = false;
            let mut raw = String::new();
            for j in items {
                let st = map_gitlab_pipeline_status(&j.status);
                match st.as_str() {
                    "failed" => {
                        has_failed = true;
                        raw = j.status.clone();
                    }
                    "pending" => {
                        has_pending = true;
                        if !has_failed {
                            raw = j.status.clone();
                        }
                    }
                    "success" => {
                        has_success = true;
                        if raw.is_empty() {
                            raw = j.status.clone();
                        }
                    }
                    _ => {
                        if raw.is_empty() {
                            raw = j.status.clone();
                        }
                    }
                }
            }
            let status = if has_failed {
                "failed"
            } else if has_pending {
                "pending"
            } else if has_success {
                "success"
            } else {
                "neutral"
            }
            .to_string();
            PullRequestStage {
                stage,
                status,
                raw_status: raw,
            }
        })
        .collect()
}

fn map_gitlab_mergeable(mr: &GlMergeRequest) -> String {
    if mr.has_conflicts {
        return "conflicting".to_string();
    }
    match mr
        .detailed_merge_status
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "mergeable" => return "mergeable".to_string(),
        "conflict" => return "conflicting".to_string(),
        "draft_status"
        | "not_approved"
        | "discussions_not_resolved"
        | "ci_must_pass"
        | "ci_still_running"
        | "blocked_status"
        | "need_rebase"
        | "not_open" => return "blocked".to_string(),
        _ => {}
    }
    match mr.merge_status.trim().to_ascii_lowercase().as_str() {
        "can_be_merged" => "mergeable".to_string(),
        "cannot_be_merged" => "conflicting".to_string(),
        _ => "unknown".to_string(),
    }
}

fn map_gitlab_pipeline_status(status: &str) -> String {
    match status.trim().to_ascii_lowercase().as_str() {
        "success" => "success".to_string(),
        "failed" => "failed".to_string(),
        "running" | "pending" | "created" | "preparing" | "waiting_for_resource" | "scheduled" => {
            "pending".to_string()
        }
        "canceled" | "cancelled" | "skipped" | "manual" => "neutral".to_string(),
        _ => "unknown".to_string(),
    }
}

fn gl_note_to_comment(n: GlNote) -> PullRequestComment {
    let (kind, body) = if let Some(rest) = n.body.strip_prefix(GITLAB_REQUEST_CHANGES_PREFIX) {
        ("changes_requested".to_string(), rest.to_string())
    } else if let Some(rest) = n.body.strip_prefix(LEGACY_GITLAB_REQUEST_CHANGES_PREFIX) {
        ("changes_requested".to_string(), rest.to_string())
    } else {
        ("comment".to_string(), n.body)
    };
    PullRequestComment {
        id: format!("n-{}", n.id),
        author: n.author.username,
        author_avatar: n.author.avatar_url,
        body,
        kind,
        created_at: parse_ts(&n.created_at).unwrap_or(0),
    }
}

fn partition_gitlab_discussions(
    discussions: Vec<GlDiscussion>,
    mr_head_sha: &str,
) -> (Vec<PullRequestComment>, Vec<PullRequestReviewThread>) {
    let mut general_comments = Vec::new();
    let mut review_threads = Vec::new();

    for discussion in discussions {
        let non_system: Vec<GlNote> = discussion.notes.into_iter().filter(|n| !n.system).collect();
        if non_system.is_empty() {
            continue;
        }

        match non_system[0].position.as_ref() {
            Some(pos) if pos.position_type.trim().eq_ignore_ascii_case("text") => {
                let id = {
                    let trimmed = discussion.id.trim();
                    if !trimmed.is_empty() {
                        trimmed.to_string()
                    } else {
                        format!("d-{}", non_system[0].id)
                    }
                };
                let file_path = if !pos.new_path.trim().is_empty() {
                    pos.new_path.trim().to_string()
                } else {
                    pos.old_path.trim().to_string()
                };
                let old_path = pos.old_path.trim().to_string();
                let new_line = pos
                    .new_line
                    .and_then(|l| u32::try_from(l).ok())
                    .filter(|&l| l > 0);
                let old_line = pos
                    .old_line
                    .and_then(|l| u32::try_from(l).ok())
                    .filter(|&l| l > 0);
                let (line, side) = if let Some(nl) = new_line {
                    (nl, ReviewLineSide::New)
                } else if let Some(ol) = old_line {
                    (ol, ReviewLineSide::Old)
                } else {
                    (0, ReviewLineSide::New)
                };

                let resolvable_notes: Vec<&GlNote> =
                    non_system.iter().filter(|n| n.resolvable).collect();
                let is_resolved =
                    !resolvable_notes.is_empty() && resolvable_notes.iter().all(|n| n.resolved);

                let pos_head = pos.head_sha.trim();
                let is_outdated = non_system[0].outdated
                    || pos.outdated
                    || (!mr_head_sha.is_empty()
                        && !pos_head.is_empty()
                        && !pos_head.eq_ignore_ascii_case(mr_head_sha));

                let comments = non_system.into_iter().map(gl_note_to_comment).collect();
                review_threads.push(PullRequestReviewThread {
                    id,
                    file_path,
                    old_path,
                    line,
                    side,
                    is_resolved,
                    is_outdated,
                    comments,
                    graphql_id: None,
                });
            }
            Some(_) => {
                // Non-text diff discussions (e.g., image/file) are excluded from general notes.
            }
            None => {
                for note in non_system {
                    general_comments.push(gl_note_to_comment(note));
                }
            }
        }
    }

    general_comments.sort_by_key(|c| c.created_at);
    (general_comments, review_threads)
}

fn parse_ts(raw: &str) -> Option<i64> {
    parse_flexible_timestamp_ms(raw)
}

#[derive(Debug, Default, Deserialize)]
struct GlUser {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    username: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlNamespace {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    full_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    kind: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlProject {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    path_with_namespace: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    default_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    http_url_to_repo: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    visibility: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlDiffRefs {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    base_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    start_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    head_sha: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlPipeline {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlPipelineJob {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    stage: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlMergeRequest {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    iid: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    draft: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    work_in_progress: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    source_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    target_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    source_project_id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    target_project_id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    merge_commit_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    squash_commit_sha: String,
    #[serde(default)]
    diff_refs: Option<GlDiffRefs>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    has_conflicts: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    merge_status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    detailed_merge_status: String,
    #[serde(default)]
    head_pipeline: Option<GlPipeline>,
    #[serde(default)]
    pipeline: Option<GlPipeline>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    updated_at: String,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author: GlUser,
}

#[derive(Debug, Default, Deserialize)]
struct GlCommit {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    short_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    committer_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    authored_date: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    committed_date: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlDiffFile {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    old_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    new_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    new_file: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    renamed_file: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    deleted_file: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    collapsed: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    too_large: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    diff: String,
}

#[derive(Debug, Default, Deserialize)]
struct GlDiscussion {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    notes: Vec<GlNote>,
}

#[derive(Debug, Default, Deserialize)]
struct GlNotePosition {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    position_type: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    head_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    old_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    new_path: String,
    #[serde(default)]
    old_line: Option<i64>,
    #[serde(default)]
    new_line: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    outdated: bool,
}

#[derive(Debug, Default, Deserialize)]
struct GlNote {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    system: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    resolvable: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    resolved: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    outdated: bool,
    #[serde(default)]
    position: Option<GlNotePosition>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author: GlUser,
}

#[derive(Debug, Default, Deserialize)]
struct GlApprovalsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    approved_by: Vec<GlApprovalUserWrap>,
}

#[derive(Debug, Default, Deserialize)]
struct GlApprovalUserWrap {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user: GlUser,
}

#[derive(Debug, Default, Deserialize)]
struct GlBranch {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    default: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    protected: bool,
}

#[derive(Debug, Default, Deserialize)]
struct GlCherryPickCommitResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    web_url: String,
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    type HandlerFn = Box<
        dyn Fn(&GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> + Send + Sync,
    >;

    struct MockTransport {
        handler: HandlerFn,
        requests: Mutex<Vec<GitForgeHttpRequest>>,
    }

    impl MockTransport {
        fn new<F>(f: F) -> Arc<Self>
        where
            F: Fn(&GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError>
                + Send
                + Sync
                + 'static,
        {
            Arc::new(Self {
                handler: Box::new(f),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    impl GitForgeHttpTransport for MockTransport {
        fn send(
            &self,
            request: GitForgeHttpRequest,
        ) -> Result<GitForgeHttpResponse, GitForgeError> {
            self.requests.lock().unwrap().push(request.clone());
            (self.handler)(&request)
        }
    }

    fn json_response(status: u16, body: &str) -> GitForgeHttpResponse {
        GitForgeHttpResponse {
            status,
            headers: HashMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn sample_gitlab_account() -> GitAccountRecord {
        GitAccountRecord {
            id: "acc-gl".to_string(),
            provider: GitProvider::Gitlab,
            label: "Work GL".to_string(),
            base_url: "https://gitlab.corp.local".to_string(),
            web_url: "https://gitlab.corp.local".to_string(),
            username: "dev".to_string(),
            token: "glpat_secret_xyz".to_string(),
            ..Default::default()
        }
    }

    fn sample_gitlab_repo() -> WatchedRepo {
        WatchedRepo {
            id: "repo-gl".to_string(),
            account_id: "acc-gl".to_string(),
            provider: GitProvider::Gitlab,
            full_name: "org/sub/service".to_string(),
            notify_new_pr: true,
            ..Default::default()
        }
    }

    #[test]
    fn gitlab_cherry_pick_creates_temp_branch_mr_and_rolls_back_on_conflict() {
        let transport = MockTransport::new(|req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/12") {
                return Ok(json_response(
                    200,
                    r#"{"iid":12,"title":"Fix cache","state":"merged","source_branch":"fix/cache","target_branch":"develop","merge_commit_sha":"deadbeef12345678","web_url":"https://gitlab.corp.local/org/sub/service/-/merge_requests/12"}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/repository/branches") {
                return Ok(json_response(201, r#"{"name":"cherry-pick-deadbeef"}"#));
            }
            if req.method == "POST" && req.url.contains("/cherry_pick") {
                return Ok(json_response(
                    400,
                    r#"{"message":"Sorry, we cannot cherry-pick this commit automatically due to conflict"}"#,
                ));
            }
            if req.method == "DELETE"
                && req
                    .url
                    .contains("/repository/branches/cherry-pick-deadbeef")
            {
                return Ok(json_response(204, ""));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport.clone());
        let err = provider
            .cherry_pick_pr(
                &sample_gitlab_account(),
                &sample_gitlab_repo(),
                12,
                &PRCherryPickInput {
                    target_branch: "staging".to_string(),
                    create_merge_request: true,
                    message: String::new(),
                },
            )
            .unwrap_err();
        assert!(matches!(err, GitForgeError::Conflict(_)));

        let requests = transport.requests.lock().unwrap();
        assert!(
            requests
                .iter()
                .any(|r| r.method == "DELETE" && r.url.contains("cherry-pick-deadbeef")),
            "expected rollback DELETE of temp branch"
        );
    }

    #[test]
    fn gitlab_cherry_pick_happy_path_creates_new_mr() {
        let transport = MockTransport::new(|req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/12") {
                return Ok(json_response(
                    200,
                    r#"{"iid":12,"title":"Fix cache","state":"merged","source_branch":"fix/cache","target_branch":"develop","merge_commit_sha":"deadbeef12345678"}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/repository/branches") {
                return Ok(json_response(201, r#"{"name":"cherry-pick-deadbeef"}"#));
            }
            if req.method == "POST" && req.url.contains("/cherry_pick") {
                return Ok(json_response(
                    201,
                    r#"{"id":"9999aaaa","web_url":"https://gitlab.corp.local/org/sub/service/-/commit/9999aaaa"}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests") {
                return Ok(json_response(
                    201,
                    r#"{"iid":25,"web_url":"https://gitlab.corp.local/org/sub/service/-/merge_requests/25"}"#,
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport);
        let res = provider
            .cherry_pick_pr(
                &sample_gitlab_account(),
                &sample_gitlab_repo(),
                12,
                &PRCherryPickInput {
                    target_branch: "staging".to_string(),
                    create_merge_request: true,
                    message: String::new(),
                },
            )
            .unwrap();
        assert!(res.cherry_picked);
        assert_eq!(res.merge_request_number, 25);
        assert_eq!(res.branch_name, "cherry-pick-deadbeef");
    }

    #[test]
    fn gitlab_list_open_prs_and_detail_handle_null_fields() {
        let transport = MockTransport::new(|req| {
            if req.url.contains("/merge_requests?state=opened") {
                return Ok(json_response(
                    200,
                    r#"[{"iid":3,"title":"Null MR","description":null,"state":"opened","draft":null,"work_in_progress":null,"source_branch":"feat/n","target_branch":"main","sha":"aaa111","merge_commit_sha":null,"squash_commit_sha":null,"web_url":"https://gitlab.corp.local/org/sub/service/-/merge_requests/3","has_conflicts":null,"merge_status":null,"detailed_merge_status":null,"created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","merged_at":null,"author":{"username":"dev","avatar_url":null}}]"#,
                ));
            }
            if req.url.contains("/pipelines?per_page=50") {
                return Ok(json_response(200, "[]"));
            }
            if req.url.ends_with("/merge_requests/3") {
                return Ok(json_response(
                    200,
                    r#"{"iid":3,"title":"Null MR","description":null,"state":"opened","draft":null,"work_in_progress":null,"source_branch":"feat/n","target_branch":"main","sha":"aaa111","merge_commit_sha":null,"squash_commit_sha":null,"web_url":"https://gitlab.corp.local/org/sub/service/-/merge_requests/3","has_conflicts":null,"merge_status":null,"detailed_merge_status":null,"created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","merged_at":null,"author":{"username":"dev","avatar_url":null}}"#,
                ));
            }
            if req.url.contains("/merge_requests/3/commits") {
                return Ok(json_response(
                    200,
                    r#"[{"id":"aaa111","short_id":null,"title":"init","message":null,"author_name":null,"committer_name":null,"authored_date":null,"committed_date":null,"created_at":"2026-12-10T01:00:00Z"}]"#,
                ));
            }
            if req.url.contains("/merge_requests/3/diffs") {
                return Ok(json_response(
                    200,
                    r#"[{"old_path":"a.rs","new_path":"a.rs","new_file":null,"renamed_file":null,"deleted_file":null,"collapsed":null,"too_large":null,"diff":null}]"#,
                ));
            }
            if req.url.contains("/merge_requests/3/notes") {
                return Ok(json_response(
                    200,
                    r#"[{"id":1,"body":null,"system":null,"created_at":"2026-12-10T01:00:00Z","author":{"username":"dev","avatar_url":null}}]"#,
                ));
            }
            if req.url.contains("/merge_requests/3/approvals") {
                return Ok(json_response(200, r#"{"approved_by":null}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport);
        let open = provider
            .list_open_prs(&sample_gitlab_account(), &sample_gitlab_repo(), "")
            .unwrap();
        assert_eq!(open.prs.len(), 1);
        assert_eq!(open.prs[0].merge_commit_sha, "");
        assert_eq!(open.prs[0].author_avatar, "");

        let bundle = provider
            .get_pr_detail(&sample_gitlab_account(), &sample_gitlab_repo(), 3)
            .unwrap();
        assert_eq!(bundle.detail.body, "");
        assert_eq!(bundle.detail.commits.len(), 1);
        assert_eq!(bundle.detail.files.len(), 1);
    }

    #[test]
    fn gitlab_list_namespaces_and_create_repo_personal_and_group() {
        let transport = MockTransport::new(|req| {
            if req.method == "GET" && req.url.contains("/namespaces") {
                return Ok(json_response(
                    200,
                    r#"[{"id":1,"name":"Dev","full_path":"dev","kind":"user"},{"id":42,"name":"Platform","full_path":"org/platform","kind":"group"}]"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/projects") {
                let body = String::from_utf8_lossy(req.body.as_deref().unwrap_or_default());
                if body.contains("\"namespace_id\":42") {
                    return Ok(json_response(
                        201,
                        r#"{"path_with_namespace":"org/platform/svc","default_branch":"main","web_url":"https://gitlab.corp.local/org/platform/svc","http_url_to_repo":"https://gitlab.corp.local/org/platform/svc.git","visibility":"private"}"#,
                    ));
                }
                return Ok(json_response(
                    201,
                    r#"{"path_with_namespace":"dev/my-app","default_branch":"main","web_url":"https://gitlab.corp.local/dev/my-app","http_url_to_repo":"https://gitlab.corp.local/dev/my-app.git","visibility":"public"}"#,
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport);
        let acc = sample_gitlab_account();

        let ns = provider.list_namespaces(&acc).unwrap();
        assert_eq!(ns.len(), 2);
        assert_eq!(ns[0].id, "1");
        assert_eq!(ns[1].kind, "group");
        assert_eq!(ns[1].full_path, "org/platform");

        let personal = provider
            .create_repo(
                &acc,
                &CreateRemoteRepoInput {
                    name: "my-app".to_string(),
                    description: "Personal".to_string(),
                    private: false,
                    namespace: String::new(),
                    auto_init: true,
                    watch: false,
                },
            )
            .unwrap();
        assert_eq!(personal.full_name, "dev/my-app");
        assert!(!personal.private);
        assert_eq!(
            personal.clone_url,
            "https://gitlab.corp.local/dev/my-app.git"
        );

        let group_repo = provider
            .create_repo(
                &acc,
                &CreateRemoteRepoInput {
                    name: "svc".to_string(),
                    description: String::new(),
                    private: true,
                    namespace: "42".to_string(),
                    auto_init: false,
                    watch: true,
                },
            )
            .unwrap();
        assert_eq!(group_repo.full_name, "org/platform/svc");
        assert!(group_repo.private);
    }

    #[test]
    fn extract_gitlab_error_message_summarizes_html_error_page() {
        let html = br#"<!DOCTYPE html>
<html>
<head>
  <title>Something went wrong (500)</title>
</head>
<body>
  <h1>500: We're sorry, something went wrong on our end</h1>
  <p>Request ID: <code>01MAQXWMXJCQFDKQFBMJ4RFQYH</code></p>
</body>
</html>"#;
        let msg = extract_gitlab_error_message(html, 500);
        assert_eq!(
            msg,
            "Something went wrong (500) (Request ID: 01MAQXWMXJCQFDKQFBMJ4RFQYH)"
        );

        let html_no_id = br#"<html><head><title>Bad Gateway</title></head><body>502</body></html>"#;
        assert_eq!(extract_gitlab_error_message(html_no_id, 502), "Bad Gateway");

        let plain = b"upstream timeout";
        assert_eq!(extract_gitlab_error_message(plain, 504), "upstream timeout");
    }

    #[test]
    fn gitlab_get_pr_detail_populates_diff_refs_and_partitions_paginated_discussions() {
        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/merge_requests/7") {
                return Ok(json_response(
                    200,
                    r#"{
                        "iid":7,
                        "title":"Add review",
                        "description":"desc",
                        "state":"opened",
                        "source_branch":"feat/review",
                        "target_branch":"main",
                        "sha":"head222",
                        "diff_refs":{"base_sha":"base000","start_sha":"start111","head_sha":"head222"},
                        "author":{"username":"alice"}
                    }"#,
                ));
            }
            if req.url.contains("/merge_requests/7/commits") {
                return Ok(json_response(200, "[]"));
            }
            if req.url.contains("/merge_requests/7/diffs") {
                return Ok(json_response(200, "[]"));
            }
            if req.url.contains("/merge_requests/7/approvals") {
                return Ok(json_response(200, r#"{"approved_by":[]}"#));
            }
            if req.url.contains("/merge_requests/7/discussions") && req.url.contains("page=2") {
                return Ok(json_response(
                    200,
                    r#"[
                        {
                            "id":"disc-old",
                            "notes":[
                                {
                                    "id":20,
                                    "body":"Deleted line concern",
                                    "system":false,
                                    "resolvable":true,
                                    "resolved":true,
                                    "position":{
                                        "position_type":"text",
                                        "head_sha":"stale999",
                                        "old_path":"src/old.rs",
                                        "new_path":"src/new.rs",
                                        "old_line":14,
                                        "new_line":null
                                    },
                                    "created_at":"2026-12-10T03:00:00Z",
                                    "author":{"username":"bob"}
                                }
                            ]
                        },
                        {
                            "id":"disc-sys",
                            "notes":[
                                {"id":21,"body":"changed title","system":true,"created_at":"2026-12-10T03:05:00Z","author":{"username":"bot"}}
                            ]
                        },
                        {
                            "id":"disc-ctx",
                            "notes":[
                                {
                                    "id":22,
                                    "body":"Context line nit",
                                    "system":false,
                                    "resolvable":true,
                                    "resolved":false,
                                    "outdated":true,
                                    "position":{
                                        "position_type":"text",
                                        "head_sha":"head222",
                                        "old_path":"src/ctx.rs",
                                        "new_path":"src/ctx.rs",
                                        "old_line":7,
                                        "new_line":7
                                    },
                                    "created_at":"2026-12-10T03:10:00Z",
                                    "author":{"username":"bob"}
                                }
                            ]
                        },
                        {
                            "id":"disc-image",
                            "notes":[
                                {
                                    "id":23,
                                    "body":"Image comment should be excluded",
                                    "system":false,
                                    "position":{
                                        "position_type":"image",
                                        "head_sha":"head222",
                                        "old_path":"logo.png",
                                        "new_path":"logo.png"
                                    },
                                    "created_at":"2026-12-10T03:15:00Z",
                                    "author":{"username":"bob"}
                                }
                            ]
                        }
                    ]"#,
                ));
            }
            if req.url.contains("/merge_requests/7/discussions") {
                let mut headers = HashMap::new();
                headers.insert("x-next-page".to_string(), "2".to_string());
                return Ok(GitForgeHttpResponse {
                    status: 200,
                    headers,
                    body: r#"[
                        {
                            "id":"disc-new",
                            "notes":[
                                {
                                    "id":10,
                                    "body":"Check bounds here",
                                    "system":false,
                                    "resolvable":true,
                                    "resolved":false,
                                    "position":{
                                        "position_type":"text",
                                        "head_sha":"head222",
                                        "old_path":"src/lib.rs",
                                        "new_path":"src/lib.rs",
                                        "new_line":42
                                    },
                                    "created_at":"2026-12-10T01:00:00Z",
                                    "author":{"username":"bob"}
                                },
                                {
                                    "id":11,
                                    "body":"resolved reply",
                                    "system":true,
                                    "created_at":"2026-12-10T01:10:00Z",
                                    "author":{"username":"system"}
                                },
                                {
                                    "id":12,
                                    "body":"Good catch, will fix",
                                    "system":false,
                                    "resolvable":true,
                                    "resolved":false,
                                    "created_at":"2026-12-10T02:00:00Z",
                                    "author":{"username":"alice"}
                                }
                            ]
                        },
                        {
                            "id":"disc-general",
                            "notes":[
                                {
                                    "id":15,
                                    "body":"**[Changes requested]**\n\nPlease add tests.",
                                    "system":false,
                                    "created_at":"2026-12-10T02:30:00Z",
                                    "author":{"username":"carol"}
                                }
                            ]
                        }
                    ]"#
                    .as_bytes()
                    .to_vec(),
                });
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport.clone());
        let bundle = provider
            .get_pr_detail(&sample_gitlab_account(), &sample_gitlab_repo(), 7)
            .unwrap();

        let refs = bundle.detail.diff_refs.expect("expected diff_refs");
        assert_eq!(refs.base_sha, "base000");
        assert_eq!(refs.start_sha, "start111");
        assert_eq!(refs.head_sha, "head222");

        // Only general non-system notes appear in detail.comments (no diff notes duplicated)
        assert_eq!(bundle.detail.comments.len(), 1);
        assert_eq!(bundle.detail.comments[0].id, "n-15");
        assert_eq!(bundle.detail.comments[0].kind, "changes_requested");
        assert_eq!(bundle.detail.comments[0].body, "Please add tests.");

        // Three text diff threads across both pages (image discussion excluded)
        assert_eq!(bundle.detail.review_threads.len(), 3);

        let t1 = &bundle.detail.review_threads[0];
        assert_eq!(t1.id, "disc-new");
        assert_eq!(t1.file_path, "src/lib.rs");
        assert_eq!(t1.old_path, "src/lib.rs");
        assert_eq!(t1.line, 42);
        assert_eq!(t1.side, ReviewLineSide::New);
        assert!(!t1.is_resolved);
        assert!(!t1.is_outdated);
        assert_eq!(t1.comments.len(), 2);
        assert_eq!(t1.comments[0].id, "n-10");
        assert_eq!(t1.comments[1].id, "n-12");

        let t2 = &bundle.detail.review_threads[1];
        assert_eq!(t2.id, "disc-old");
        assert_eq!(t2.file_path, "src/new.rs");
        assert_eq!(t2.old_path, "src/old.rs");
        assert_eq!(t2.line, 14);
        assert_eq!(t2.side, ReviewLineSide::Old);
        assert!(t2.is_resolved);
        assert!(t2.is_outdated);
        assert_eq!(t2.comments.len(), 1);
        assert_eq!(t2.comments[0].id, "n-20");

        let t3 = &bundle.detail.review_threads[2];
        assert_eq!(t3.id, "disc-ctx");
        assert_eq!(t3.file_path, "src/ctx.rs");
        assert_eq!(t3.old_path, "src/ctx.rs");
        assert_eq!(t3.line, 7);
        assert_eq!(t3.side, ReviewLineSide::New);
        assert!(!t3.is_resolved);
        assert!(t3.is_outdated);
        assert_eq!(t3.comments.len(), 1);
        assert_eq!(t3.comments[0].id, "n-22");

        assert!(
            !bundle
                .detail
                .review_threads
                .iter()
                .any(|t| t.id == "disc-image"),
            "non-text image discussion must not appear in review_threads"
        );
        assert!(
            !bundle
                .detail
                .comments
                .iter()
                .any(|c| c.body.contains("Image comment")),
            "non-text image discussion must not leak into general comments"
        );
        let requests = transport.requests.lock().unwrap();
        assert!(
            !requests
                .iter()
                .any(|r| r.url.contains("/merge_requests/7/notes")),
            "should not request /notes when /discussions succeeds"
        );
    }

    #[test]
    fn gitlab_submit_review_posts_positions_tracks_partial_failures_and_posts_verdict() {
        let transport = MockTransport::new(|req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/9") {
                return Ok(json_response(
                    200,
                    r#"{"iid":9,"diff_refs":{"base_sha":"b1","start_sha":"s1","head_sha":"h1"}}"#,
                ));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/9/discussions") {
                let body_str = String::from_utf8_lossy(req.body.as_deref().unwrap_or_default());
                if body_str.contains("bad-line") {
                    return Ok(json_response(
                        400,
                        r#"{"message":"400 Bad request - Note position line_code can't be blank"}"#,
                    ));
                }
                return Ok(json_response(201, r#"{"id":"disc-created"}"#));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/9/notes") {
                return Ok(json_response(201, r#"{"id":99}"#));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/9/approve") {
                return Ok(json_response(201, r#"{"approved":true}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport.clone());
        let input = PRReviewInput {
            action: "request_changes".to_string(),
            body: "Fix the failing cases.".to_string(),
            comments: vec![
                crate::gitforge::models::PRInlineReviewCommentInput {
                    id: "c-ok-new".to_string(),
                    file_path: "src/a.rs".to_string(),
                    old_path: String::new(),
                    line: 10,
                    side: ReviewLineSide::New,
                    body: "Use checked_add".to_string(),
                },
                crate::gitforge::models::PRInlineReviewCommentInput {
                    id: "c-fail".to_string(),
                    file_path: "src/b.rs".to_string(),
                    old_path: "src/b.rs".to_string(),
                    line: 999,
                    side: ReviewLineSide::New,
                    body: "bad-line comment".to_string(),
                },
                crate::gitforge::models::PRInlineReviewCommentInput {
                    id: "c-ok-old".to_string(),
                    file_path: "src/new_c.rs".to_string(),
                    old_path: "src/old_c.rs".to_string(),
                    line: 5,
                    side: ReviewLineSide::Old,
                    body: "Restore guard".to_string(),
                },
            ],
            ..Default::default()
        };

        let res = provider
            .submit_review(&sample_gitlab_account(), &sample_gitlab_repo(), 9, &input)
            .unwrap();

        assert!(!res.ok);
        assert_eq!(res.submitted_comment_ids, vec!["c-ok-new", "c-ok-old"]);
        assert_eq!(res.failed_comment_ids, vec!["c-fail"]);
        assert!(res.warning.contains("c-fail"));

        let requests = transport.requests.lock().unwrap();
        let disc_bodies: Vec<Value> = requests
            .iter()
            .filter(|r| r.method == "POST" && r.url.ends_with("/merge_requests/9/discussions"))
            .map(|r| serde_json::from_slice(r.body.as_deref().unwrap()).unwrap())
            .collect();
        assert_eq!(disc_bodies.len(), 3);

        // Verify new-line position fields
        assert_eq!(disc_bodies[0]["position"]["position_type"], "text");
        assert_eq!(disc_bodies[0]["position"]["base_sha"], "b1");
        assert_eq!(disc_bodies[0]["position"]["start_sha"], "s1");
        assert_eq!(disc_bodies[0]["position"]["head_sha"], "h1");
        assert_eq!(disc_bodies[0]["position"]["old_path"], "src/a.rs");
        assert_eq!(disc_bodies[0]["position"]["new_path"], "src/a.rs");
        assert_eq!(disc_bodies[0]["position"]["new_line"], 10);
        assert!(disc_bodies[0]["position"].get("old_line").is_none());

        // Verify old-line position fields
        assert_eq!(disc_bodies[2]["position"]["old_path"], "src/old_c.rs");
        assert_eq!(disc_bodies[2]["position"]["new_path"], "src/new_c.rs");
        assert_eq!(disc_bodies[2]["position"]["old_line"], 5);
        assert!(disc_bodies[2]["position"].get("new_line").is_none());

        // Verify verdict note posted AFTER discussions with prefix
        let last_req = requests.last().unwrap();
        assert_eq!(last_req.method, "POST");
        assert!(last_req.url.ends_with("/merge_requests/9/notes"));
        let note_json: Value = serde_json::from_slice(last_req.body.as_deref().unwrap()).unwrap();
        assert_eq!(
            note_json["body"],
            format!("{GITLAB_REQUEST_CHANGES_PREFIX}Fix the failing cases.")
        );
    }

    #[test]
    fn gitlab_reply_and_resolve_review_thread() {
        let transport = MockTransport::new(|req| {
            if req.method == "POST"
                && req
                    .url
                    .ends_with("/merge_requests/7/discussions/disc-1/notes")
            {
                return Ok(json_response(201, r#"{"id":55}"#));
            }
            if req.method == "PUT" && req.url.ends_with("/merge_requests/7/discussions/disc-1") {
                return Ok(json_response(200, r#"{"id":"disc-1","resolved":true}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });

        let provider = GitLabProvider::new(transport.clone());
        let acc = sample_gitlab_account();
        let repo = sample_gitlab_repo();

        provider
            .reply_review_thread(&acc, &repo, 7, "disc-1", "Done, updated!")
            .unwrap();
        provider
            .resolve_review_thread(&acc, &repo, 7, "disc-1", true)
            .unwrap();
        provider
            .resolve_review_thread(&acc, &repo, 7, "disc-1", false)
            .unwrap();

        let requests = transport.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);

        let reply_body: Value =
            serde_json::from_slice(requests[0].body.as_deref().unwrap()).unwrap();
        assert_eq!(reply_body["body"], "Done, updated!");

        let resolve_body: Value =
            serde_json::from_slice(requests[1].body.as_deref().unwrap()).unwrap();
        assert_eq!(resolve_body["resolved"], true);

        let unresolve_body: Value =
            serde_json::from_slice(requests[2].body.as_deref().unwrap()).unwrap();
        assert_eq!(unresolve_body["resolved"], false);

        assert!(matches!(
            provider.reply_review_thread(&acc, &repo, 7, "   ", "body"),
            Err(GitForgeError::InvalidInput(_))
        ));
        assert!(matches!(
            provider.reply_review_thread(&acc, &repo, 7, "disc-1", "   "),
            Err(GitForgeError::InvalidInput(_))
        ));
        assert!(matches!(
            provider.resolve_review_thread(&acc, &repo, 7, "   ", true),
            Err(GitForgeError::InvalidInput(_))
        ));
    }

    #[test]
    fn gitlab_submit_review_covers_approve_comment_empty_and_verdict_failure() {
        let mr_json = r#"{"iid":18,"sha":"h1","diff_refs":{"base_sha":"b1","start_sha":"s1","head_sha":"h1"}}"#;
        let acc = sample_gitlab_account();
        let repo = sample_gitlab_repo();

        // 1. approve with inline comment + summary body: discussions -> approve -> notes
        let transport_approve = MockTransport::new(move |req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/18") {
                return Ok(json_response(200, mr_json));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/discussions") {
                return Ok(json_response(201, r#"{"id":"d-1"}"#));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/approve") {
                return Ok(json_response(201, r#"{"approved":true}"#));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/notes") {
                return Ok(json_response(201, r#"{"id":1}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });
        let provider_approve = GitLabProvider::new(transport_approve.clone());
        let res_approve = provider_approve
            .submit_review(
                &acc,
                &repo,
                18,
                &PRReviewInput {
                    action: "approve".to_string(),
                    body: "LGTM with nit".to_string(),
                    comments: vec![crate::gitforge::models::PRInlineReviewCommentInput {
                        id: "c1".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        old_path: String::new(),
                        line: 12,
                        side: ReviewLineSide::New,
                        body: "Minor nit".to_string(),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(res_approve.ok);
        assert_eq!(res_approve.submitted_comment_ids, vec!["c1"]);
        assert!(res_approve.failed_comment_ids.is_empty());
        let reqs = transport_approve.requests.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[1].url.ends_with("/discussions"));
        assert!(reqs[2].url.ends_with("/approve"));
        assert!(reqs[3].url.ends_with("/notes"));

        // 2. comment with inline comment and empty body: no /notes POST
        let transport_comment = MockTransport::new(move |req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/18") {
                return Ok(json_response(200, mr_json));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/discussions") {
                return Ok(json_response(201, r#"{"id":"d-2"}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });
        let provider_comment = GitLabProvider::new(transport_comment.clone());
        let res_comment = provider_comment
            .submit_review(
                &acc,
                &repo,
                18,
                &PRReviewInput {
                    action: "comment".to_string(),
                    body: String::new(),
                    comments: vec![crate::gitforge::models::PRInlineReviewCommentInput {
                        id: "c1".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        old_path: String::new(),
                        line: 5,
                        side: ReviewLineSide::New,
                        body: "Question".to_string(),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(res_comment.ok);
        assert_eq!(res_comment.submitted_comment_ids, vec!["c1"]);
        let comment_reqs = transport_comment.requests.lock().unwrap();
        assert!(!comment_reqs.iter().any(|r| r.url.ends_with("/notes")));

        // 3. approve with empty comments: skips GET /merge_requests/18
        let transport_empty = MockTransport::new(|req| {
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/approve") {
                return Ok(json_response(201, r#"{"approved":true}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });
        let provider_empty = GitLabProvider::new(transport_empty.clone());
        let res_empty = provider_empty
            .submit_review(
                &acc,
                &repo,
                18,
                &PRReviewInput {
                    action: "approve".to_string(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(res_empty.ok);
        let empty_reqs = transport_empty.requests.lock().unwrap();
        assert_eq!(empty_reqs.len(), 1);
        assert!(empty_reqs[0].url.ends_with("/merge_requests/18/approve"));

        // 4. verdict failure (403) after inline comment succeeded + token scrubbing
        let secret = acc.token.clone();
        let transport_fail_verdict = MockTransport::new(move |req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/18") {
                return Ok(json_response(200, mr_json));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/discussions") {
                return Ok(json_response(201, r#"{"id":"d-3"}"#));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/approve") {
                return Ok(json_response(
                    403,
                    &format!(r#"{{"message":"forbidden for token {secret}"}}"#),
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });
        let provider_fail_verdict = GitLabProvider::new(transport_fail_verdict);
        let res_fail_verdict = provider_fail_verdict
            .submit_review(
                &acc,
                &repo,
                18,
                &PRReviewInput {
                    action: "approve".to_string(),
                    comments: vec![crate::gitforge::models::PRInlineReviewCommentInput {
                        id: "c1".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        old_path: String::new(),
                        line: 8,
                        side: ReviewLineSide::New,
                        body: "Looks solid".to_string(),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!res_fail_verdict.ok);
        assert_eq!(res_fail_verdict.submitted_comment_ids, vec!["c1"]);
        assert!(res_fail_verdict.failed_comment_ids.is_empty());
        assert!(!res_fail_verdict.warning.is_empty());
        assert!(!res_fail_verdict.warning.contains(&acc.token));
        assert!(res_fail_verdict.warning.contains("[REDACTED]"));

        // 5. inline comment failure body containing token is redacted in warning
        let secret2 = acc.token.clone();
        let transport_redact_inline = MockTransport::new(move |req| {
            if req.method == "GET" && req.url.ends_with("/merge_requests/18") {
                return Ok(json_response(200, mr_json));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/discussions") {
                return Ok(json_response(
                    400,
                    &format!(r#"{{"message":"bad position for {secret2}"}}"#),
                ));
            }
            if req.method == "POST" && req.url.ends_with("/merge_requests/18/notes") {
                return Ok(json_response(201, r#"{"id":2}"#));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#))
        });
        let provider_redact_inline = GitLabProvider::new(transport_redact_inline);
        let res_redact = provider_redact_inline
            .submit_review(
                &acc,
                &repo,
                18,
                &PRReviewInput {
                    action: "request_changes".to_string(),
                    body: "Fix it".to_string(),
                    comments: vec![crate::gitforge::models::PRInlineReviewCommentInput {
                        id: "c-bad".to_string(),
                        file_path: "src/lib.rs".to_string(),
                        old_path: String::new(),
                        line: 10,
                        side: ReviewLineSide::New,
                        body: "Oops".to_string(),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!res_redact.ok);
        assert_eq!(res_redact.failed_comment_ids, vec!["c-bad"]);
        assert!(res_redact.warning.contains("c-bad"));
        assert!(!res_redact.warning.contains(&acc.token));
        assert!(res_redact.warning.contains("[REDACTED]"));
    }
}
