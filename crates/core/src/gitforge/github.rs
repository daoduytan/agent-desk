use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::gitdiff::{DiffFileStatus, DiffFileSummary, SessionFileDiff};
use crate::gitforge::lineage::{extract_cherry_pick_parent_number, parse_pr_unified_patch};
use crate::gitforge::models::{
    CreateRemoteRepoInput, CreatedRemoteRepo, GitAccountRecord, GitNamespace, GitProvider,
    OpenPRsResult, PRCreateInput, PRCreateResult, PRDetailBundle, PRMergeInput, PRMergeResult,
    PRReviewInput, PullRequestCheck, PullRequestComment, PullRequestCommit, PullRequestDetail,
    PullRequestStage, PullRequestSummary, RemoteRepoCandidate, WatchedRepo, now_epoch_ms,
    redact_token, resolve_same_origin_url, split_github_repo_full_name, url_encode_path_segment,
};
use crate::gitforge::transport::{
    ACTION_TIMEOUT, GitForgeError, GitForgeHttpRequest, GitForgeHttpResponse,
    GitForgeHttpTransport, LIST_TIMEOUT, MAX_ERROR_BODY_BYTES,
};
use crate::models::deserialize_null_default;
use crate::time_parse::parse_flexible_timestamp_ms;

const DEFAULT_GITHUB_BASE_URL: &str = "https://api.github.com";
const GITHUB_API_VERSION: &str = "2022-11-28";
const GITHUB_ACCEPT_HEADER: &str = "application/vnd.github+json";
const GITFORGE_USER_AGENT: &str = "agent-desk";
const MAX_PAGINATION_PAGES: usize = 5;
const MAX_PR_FILES: usize = 500;

/// GitHub REST API v3 provider backed by a pluggable [`GitForgeHttpTransport`].
pub struct GitHubProvider {
    transport: Arc<dyn GitForgeHttpTransport>,
}

impl GitHubProvider {
    pub fn new(transport: Arc<dyn GitForgeHttpTransport>) -> Self {
        Self { transport }
    }

    pub fn verify_account(
        &self,
        acc: &GitAccountRecord,
    ) -> Result<(String, String), GitForgeError> {
        let (user, _headers, _status): (GhUser, _, _) =
            self.do_json(acc, "GET", "/user", "", None, LIST_TIMEOUT)?;
        Ok((user.login, user.avatar_url))
    }

    pub fn list_remote_repos(
        &self,
        acc: &GitAccountRecord,
        query: &str,
    ) -> Result<Vec<RemoteRepoCandidate>, GitForgeError> {
        let needle = query.trim().to_ascii_lowercase();
        let mut next_path =
            "/user/repos?affiliation=owner,collaborator,organization_member&sort=updated&per_page=100"
                .to_string();
        let mut candidates = Vec::new();

        for _ in 0..MAX_PAGINATION_PAGES {
            if next_path.is_empty() {
                break;
            }
            let (repos, headers, _status): (Vec<GhRepo>, _, _) =
                self.do_json(acc, "GET", &next_path, "", None, LIST_TIMEOUT)?;
            for repo in repos {
                if !needle.is_empty() && !repo.full_name.to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                candidates.push(RemoteRepoCandidate {
                    full_name: repo.full_name,
                    default_branch: repo.default_branch,
                    web_url: repo.html_url,
                    private: repo.private,
                    already_watched: false,
                    local_project_name: String::new(),
                });
            }
            next_path = headers
                .get("link")
                .map(|v| parse_next_link(v))
                .unwrap_or_default();
        }
        Ok(candidates)
    }

    pub fn list_namespaces(
        &self,
        acc: &GitAccountRecord,
    ) -> Result<Vec<GitNamespace>, GitForgeError> {
        let mut out = Vec::new();
        let (user, _, _): (GhUser, _, _) =
            self.do_json(acc, "GET", "/user", "", None, LIST_TIMEOUT)?;
        if !user.login.trim().is_empty() {
            out.push(GitNamespace {
                id: user.login.clone(),
                name: user.login.clone(),
                full_path: user.login,
                kind: "user".to_string(),
            });
        }
        if let Ok((orgs, _, _)) = self.do_json::<Vec<GhOrg>>(
            acc,
            "GET",
            "/user/orgs?per_page=100",
            "",
            None,
            LIST_TIMEOUT,
        ) {
            for org in orgs {
                if org.login.trim().is_empty() {
                    continue;
                }
                out.push(GitNamespace {
                    id: org.login.clone(),
                    name: org.login.clone(),
                    full_path: org.login,
                    kind: "org".to_string(),
                });
            }
        }
        Ok(out)
    }

    pub fn create_repo(
        &self,
        acc: &GitAccountRecord,
        input: &CreateRemoteRepoInput,
    ) -> Result<CreatedRemoteRepo, GitForgeError> {
        let ns = input.namespace.trim();
        let path = if ns.is_empty() || ns.eq_ignore_ascii_case(acc.username.trim()) {
            "/user/repos".to_string()
        } else {
            format!("/orgs/{}/repos", url_encode_path_segment(ns))
        };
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
        payload_map.insert("private".to_string(), Value::Bool(input.private));
        payload_map.insert("auto_init".to_string(), Value::Bool(input.auto_init));
        let payload = serde_json::to_vec(&Value::Object(payload_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let (repo, _, _): (GhRepo, _, _) =
            self.do_json(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(CreatedRemoteRepo {
            full_name: repo.full_name,
            default_branch: repo.default_branch,
            web_url: repo.html_url,
            clone_url: repo.clone_url,
            private: repo.private,
            watched_repo: None,
        })
    }

    pub fn list_open_prs(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        etag: &str,
    ) -> Result<OpenPRsResult, GitForgeError> {
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let path = format!(
            "/repos/{}/{}/pulls?state=open&sort=updated&direction=desc&per_page=50",
            url_encode_path_segment(&owner),
            url_encode_path_segment(&name)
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
        let prs: Vec<GhPullRequest> = decode_json(&resp.body, &acc.token)?;
        let runs_by_sha = if prs.is_empty() {
            HashMap::new()
        } else {
            self.fetch_repo_workflow_runs_by_sha(acc, &owner, &name)
        };
        let summaries = prs
            .into_iter()
            .map(|pr| {
                let mut summary = to_pull_request_summary(acc, repo, &pr);
                apply_github_run_status_to_summary(&mut summary, &pr, &runs_by_sha);
                summary
            })
            .collect();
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
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let path = format!(
            "/repos/{}/{}/pulls?state=closed&sort=updated&direction=desc&per_page=30",
            url_encode_path_segment(&owner),
            url_encode_path_segment(&name)
        );
        let (prs, _headers, _status): (Vec<GhPullRequest>, _, _) =
            self.do_json(acc, "GET", &path, "", None, LIST_TIMEOUT)?;
        let merged_prs: Vec<GhPullRequest> = prs
            .into_iter()
            .filter(|pr| pr.merged || pr.merged_at.is_some())
            .take(20)
            .collect();
        let runs_by_sha = if merged_prs.is_empty() {
            HashMap::new()
        } else {
            self.fetch_repo_workflow_runs_by_sha(acc, &owner, &name)
        };
        Ok(merged_prs
            .into_iter()
            .map(|pr| {
                let mut summary = to_pull_request_summary(acc, repo, &pr);
                apply_github_run_status_to_summary(&mut summary, &pr, &runs_by_sha);
                summary
            })
            .collect())
    }

    pub fn get_pr_summary(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
    ) -> Result<PullRequestSummary, GitForgeError> {
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let path = format!(
            "/repos/{}/{}/pulls/{number}",
            url_encode_path_segment(&owner),
            url_encode_path_segment(&name)
        );
        let (pr, _headers, _status): (GhPullRequest, _, _) =
            self.do_json(acc, "GET", &path, "", None, LIST_TIMEOUT)?;
        Ok(to_pull_request_summary(acc, repo, &pr))
    }

    pub fn get_pr_detail(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
    ) -> Result<PRDetailBundle, GitForgeError> {
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let enc_owner = url_encode_path_segment(&owner);
        let enc_name = url_encode_path_segment(&name);

        let pr_path = format!("/repos/{enc_owner}/{enc_name}/pulls/{number}");
        let (pr, _headers, _status): (GhPullRequest, _, _) =
            self.do_json(acc, "GET", &pr_path, "", None, ACTION_TIMEOUT)?;

        let commits_path =
            format!("/repos/{enc_owner}/{enc_name}/pulls/{number}/commits?per_page=100");
        let gh_commits: Vec<GhCommit> = self
            .do_json(acc, "GET", &commits_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .unwrap_or_default();

        let files_path = format!("/repos/{enc_owner}/{enc_name}/pulls/{number}/files?per_page=100");
        let (gh_files, diff_truncated) = self.fetch_pr_files(acc, &files_path)?;

        let issue_comments_path =
            format!("/repos/{enc_owner}/{enc_name}/issues/{number}/comments?per_page=100");
        let gh_comments: Vec<GhIssueComment> = self
            .do_json(acc, "GET", &issue_comments_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .unwrap_or_default();

        let reviews_path =
            format!("/repos/{enc_owner}/{enc_name}/pulls/{number}/reviews?per_page=100");
        let gh_reviews: Vec<GhReview> = self
            .do_json(acc, "GET", &reviews_path, "", None, ACTION_TIMEOUT)
            .map(|(v, _, _)| v)
            .unwrap_or_default();

        let mut checks = Vec::new();
        let head_sha = pr.head.sha.trim().to_string();
        if !head_sha.is_empty() {
            let check_runs_path = format!(
                "/repos/{enc_owner}/{enc_name}/commits/{}/check-runs?per_page=100",
                url_encode_path_segment(&head_sha)
            );
            if let Ok((runs, _, _)) = self.do_json::<GhCheckRunsResponse>(
                acc,
                "GET",
                &check_runs_path,
                "",
                None,
                ACTION_TIMEOUT,
            ) {
                for run in runs.check_runs {
                    let status = map_github_check_status(&run.status, &run.conclusion);
                    checks.push(PullRequestCheck {
                        name: run.name,
                        stage: String::new(),
                        status,
                        raw_status: if !run.conclusion.is_empty() {
                            run.conclusion
                        } else {
                            run.status
                        },
                        web_url: run.html_url,
                    });
                }
            }
            let status_path = format!(
                "/repos/{enc_owner}/{enc_name}/commits/{}/status",
                url_encode_path_segment(&head_sha)
            );
            if let Ok((combined, _, _)) = self.do_json::<GhCombinedStatusResponse>(
                acc,
                "GET",
                &status_path,
                "",
                None,
                ACTION_TIMEOUT,
            ) {
                for st in combined.statuses {
                    checks.push(PullRequestCheck {
                        name: st.context,
                        stage: String::new(),
                        status: map_github_commit_status(&st.state),
                        raw_status: st.state,
                        web_url: st.target_url,
                    });
                }
            }
        }

        let repo_path = format!("/repos/{enc_owner}/{enc_name}");
        let allowed_merge_methods =
            match self.do_json::<GhRepo>(acc, "GET", &repo_path, "", None, ACTION_TIMEOUT) {
                Ok((r, _, _)) => {
                    let mut methods = Vec::new();
                    if r.allow_merge_commit.unwrap_or(true) {
                        methods.push("merge".to_string());
                    }
                    if r.allow_squash_merge.unwrap_or(true) {
                        methods.push("squash".to_string());
                    }
                    if r.allow_rebase_merge.unwrap_or(true) {
                        methods.push("rebase".to_string());
                    }
                    if methods.is_empty() {
                        vec!["merge".to_string()]
                    } else {
                        methods
                    }
                }
                Err(_) => vec![
                    "merge".to_string(),
                    "squash".to_string(),
                    "rebase".to_string(),
                ],
            };

        let commits: Vec<PullRequestCommit> = gh_commits
            .into_iter()
            .map(|c| {
                let short_sha = short_sha(&c.sha);
                let author_name = if !c.commit.author.name.is_empty() {
                    c.commit.author.name
                } else {
                    c.commit.committer.name
                };
                let created_at = parse_ts(&c.commit.author.date)
                    .or_else(|| parse_ts(&c.commit.committer.date))
                    .unwrap_or(0);
                let author_username = c.author.map(|a| a.login).unwrap_or_default();
                PullRequestCommit {
                    sha: c.sha,
                    short_sha,
                    message: c.commit.message,
                    author_name,
                    author_username,
                    created_at,
                }
            })
            .collect();

        let mut comments = Vec::new();
        for c in gh_comments {
            comments.push(PullRequestComment {
                id: format!("c-{}", c.id),
                author: c.user.login,
                author_avatar: c.user.avatar_url,
                body: c.body,
                kind: "comment".to_string(),
                created_at: parse_ts(&c.created_at).unwrap_or(0),
            });
        }

        // Track latest meaningful review state per reviewer for approval count.
        let mut latest_review_state: HashMap<String, String> = HashMap::new();
        for rev in gh_reviews {
            let state_upper = rev.state.trim().to_ascii_uppercase();
            let reviewer = rev.user.login.trim().to_string();
            let kind = match state_upper.as_str() {
                "APPROVED" => {
                    if !reviewer.is_empty() {
                        latest_review_state
                            .insert(reviewer.to_ascii_lowercase(), "APPROVED".to_string());
                    }
                    "approved"
                }
                "CHANGES_REQUESTED" => {
                    if !reviewer.is_empty() {
                        latest_review_state.insert(
                            reviewer.to_ascii_lowercase(),
                            "CHANGES_REQUESTED".to_string(),
                        );
                    }
                    "changes_requested"
                }
                "DISMISSED" => {
                    if !reviewer.is_empty() {
                        latest_review_state.remove(&reviewer.to_ascii_lowercase());
                    }
                    continue;
                }
                _ => "comment",
            };
            if kind == "comment" && rev.body.trim().is_empty() {
                continue;
            }
            comments.push(PullRequestComment {
                id: format!("r-{}", rev.id),
                author: reviewer,
                author_avatar: rev.user.avatar_url,
                body: rev.body,
                kind: kind.to_string(),
                created_at: parse_ts(&rev.submitted_at).unwrap_or(0),
            });
        }
        comments.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });

        let approved_count = latest_review_state
            .values()
            .filter(|s| s.as_str() == "APPROVED")
            .count();
        let my_user = acc.username.trim().to_ascii_lowercase();
        let approved_by_me = !my_user.is_empty()
            && latest_review_state
                .get(&my_user)
                .is_some_and(|s| s == "APPROVED");

        let mut files = Vec::with_capacity(gh_files.len());
        let mut file_patches: HashMap<String, SessionFileDiff> =
            HashMap::with_capacity(gh_files.len());
        let mut total_additions = 0_usize;
        let mut total_deletions = 0_usize;

        for f in gh_files {
            let status = map_github_file_status(&f.status);
            let is_binary = f.patch.is_empty() && f.additions == 0 && f.deletions == 0;
            let mut parsed = parse_pr_unified_patch(
                &f.filename,
                &f.previous_filename,
                status,
                &f.patch,
                is_binary,
            );
            if parsed.additions == 0 && f.additions > 0 {
                parsed.additions = f.additions;
            }
            if parsed.deletions == 0 && f.deletions > 0 {
                parsed.deletions = f.deletions;
            }
            total_additions = total_additions.saturating_add(parsed.additions);
            total_deletions = total_deletions.saturating_add(parsed.deletions);
            files.push(DiffFileSummary {
                path: f.filename.clone(),
                old_path: f.previous_filename.clone(),
                status,
                additions: parsed.additions,
                deletions: parsed.deletions,
                is_binary: parsed.is_binary,
                touched_by_task: false,
                ..DiffFileSummary::default()
            });
            file_patches.insert(f.filename, parsed);
        }

        let ci_status = aggregate_checks_ci_status(&checks);
        let mergeable = map_github_mergeable(pr.mergeable, &pr.mergeable_state);
        let can_delete_source_branch =
            is_same_github_repo(&pr.head, &pr.base) && !pr.head.ref_name.trim().is_empty();

        let mut summary = to_pull_request_summary(acc, repo, &pr);
        summary.ci_status = ci_status;
        summary.mergeable = mergeable;
        let total_files = files.len();
        let comments_count = comments.len();

        let detail = PullRequestDetail {
            summary,
            body: pr.body,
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
            allowed_merge_methods,
            can_delete_source_branch,
            parent_pr: None,
            sibling_cherry_picks: Vec::new(),
            diff_refs: None,
            review_threads: Vec::new(),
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
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let path = format!(
            "/repos/{}/{}/issues/{number}/comments",
            url_encode_path_segment(&owner),
            url_encode_path_segment(&name)
        );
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
    ) -> Result<(), GitForgeError> {
        let action = input.action.trim().to_ascii_lowercase();
        let body = input.body.trim();
        let event = match action.as_str() {
            "approve" => "APPROVE",
            "request_changes" => {
                if body.is_empty() {
                    return Err(GitForgeError::InvalidInput(
                        "review body is required for request_changes".to_string(),
                    ));
                }
                "REQUEST_CHANGES"
            }
            "comment" => {
                if body.is_empty() {
                    return Err(GitForgeError::InvalidInput(
                        "review body is required".to_string(),
                    ));
                }
                "COMMENT"
            }
            _ => {
                return Err(GitForgeError::InvalidInput(format!(
                    "unsupported review action '{}'",
                    input.action
                )));
            }
        };

        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let path = format!(
            "/repos/{}/{}/pulls/{number}/reviews",
            url_encode_path_segment(&owner),
            url_encode_path_segment(&name)
        );
        let mut map = serde_json::Map::new();
        map.insert("event".to_string(), Value::String(event.to_string()));
        if !body.is_empty() {
            map.insert("body".to_string(), Value::String(body.to_string()));
        }
        let payload = serde_json::to_vec(&Value::Object(map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;
        let _ = self.send_raw(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(())
    }

    pub fn create_pr(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        input: &PRCreateInput,
    ) -> Result<PRCreateResult, GitForgeError> {
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let enc_owner = url_encode_path_segment(&owner);
        let enc_name = url_encode_path_segment(&name);
        let path = format!("/repos/{enc_owner}/{enc_name}/pulls");

        let mut payload_map = serde_json::Map::new();
        payload_map.insert(
            "title".to_string(),
            Value::String(input.title.trim().to_string()),
        );
        payload_map.insert("body".to_string(), Value::String(input.body.clone()));
        payload_map.insert(
            "head".to_string(),
            Value::String(input.head_branch.trim().to_string()),
        );
        payload_map.insert(
            "base".to_string(),
            Value::String(input.base_branch.trim().to_string()),
        );
        payload_map.insert("draft".to_string(), Value::Bool(input.draft));
        let payload = serde_json::to_vec(&Value::Object(payload_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let (pr, _, _) =
            self.do_json::<GhPullRequest>(acc, "POST", &path, "", Some(payload), ACTION_TIMEOUT)?;
        Ok(PRCreateResult {
            number: pr.number,
            title: pr.title,
            html_url: pr.html_url,
            head_branch: if pr.head.ref_name.is_empty() {
                input.head_branch.trim().to_string()
            } else {
                pr.head.ref_name
            },
            base_branch: if pr.base.ref_name.is_empty() {
                input.base_branch.trim().to_string()
            } else {
                pr.base.ref_name
            },
            draft: pr.draft,
        })
    }

    pub fn merge_pr(
        &self,
        acc: &GitAccountRecord,
        repo: &WatchedRepo,
        number: i64,
        input: &PRMergeInput,
    ) -> Result<PRMergeResult, GitForgeError> {
        let (owner, name) =
            split_github_repo_full_name(&repo.full_name).map_err(GitForgeError::InvalidInput)?;
        let enc_owner = url_encode_path_segment(&owner);
        let enc_name = url_encode_path_segment(&name);

        let method = match input.method.trim().to_ascii_lowercase().as_str() {
            "" | "merge" => "merge",
            "squash" => "squash",
            "rebase" => "rebase",
            other => {
                return Err(GitForgeError::InvalidInput(format!(
                    "unsupported merge method '{other}'"
                )));
            }
        };

        let mut source_branch_to_delete = String::new();
        if input.delete_branch {
            let pr_path = format!("/repos/{enc_owner}/{enc_name}/pulls/{number}");
            if let Ok((pr, _, _)) =
                self.do_json::<GhPullRequest>(acc, "GET", &pr_path, "", None, ACTION_TIMEOUT)
                && is_same_github_repo(&pr.head, &pr.base)
            {
                source_branch_to_delete = pr.head.ref_name;
            }
        }

        let mut body_map = serde_json::Map::new();
        body_map.insert(
            "merge_method".to_string(),
            Value::String(method.to_string()),
        );
        if !input.head_sha.trim().is_empty() {
            body_map.insert(
                "sha".to_string(),
                Value::String(input.head_sha.trim().to_string()),
            );
        }
        if !input.commit_message.trim().is_empty() {
            body_map.insert(
                "commit_message".to_string(),
                Value::String(input.commit_message.trim().to_string()),
            );
        }
        let payload = serde_json::to_vec(&Value::Object(body_map))
            .map_err(|e| GitForgeError::InvalidInput(e.to_string()))?;

        let merge_path = format!("/repos/{enc_owner}/{enc_name}/pulls/{number}/merge");
        let (resp, _, _): (GhMergeResponse, _, _) =
            self.do_json(acc, "PUT", &merge_path, "", Some(payload), ACTION_TIMEOUT)?;

        let mut deleted_branch = false;
        let mut warning = String::new();
        if resp.merged && input.delete_branch && !source_branch_to_delete.is_empty() {
            let encoded_ref = source_branch_to_delete
                .split('/')
                .map(url_encode_path_segment)
                .collect::<Vec<_>>()
                .join("/");
            let del_path = format!("/repos/{enc_owner}/{enc_name}/git/refs/heads/{encoded_ref}");
            match self.send_raw(acc, "DELETE", &del_path, "", None, ACTION_TIMEOUT) {
                Ok(_) => deleted_branch = true,
                Err(err) => {
                    warning = format!(
                        "Merged successfully, but failed to delete source branch '{}': {}",
                        source_branch_to_delete,
                        err.scrub_secret(&acc.token)
                    );
                }
            }
        }

        Ok(PRMergeResult {
            merged: resp.merged,
            sha: resp.sha,
            message: resp.message,
            deleted_branch,
            warning,
        })
    }

    fn fetch_pr_files(
        &self,
        acc: &GitAccountRecord,
        initial_path: &str,
    ) -> Result<(Vec<GhPRFile>, bool), GitForgeError> {
        let mut next_path = initial_path.to_string();
        let mut files = Vec::new();
        let mut truncated = false;

        for _ in 0..MAX_PAGINATION_PAGES {
            if next_path.is_empty() {
                break;
            }
            let (page_files, headers, _status): (Vec<GhPRFile>, _, _) =
                self.do_json(acc, "GET", &next_path, "", None, ACTION_TIMEOUT)?;
            for file in page_files {
                if files.len() >= MAX_PR_FILES {
                    truncated = true;
                    break;
                }
                files.push(file);
            }
            if truncated {
                break;
            }
            next_path = headers
                .get("link")
                .map(|v| parse_next_link(v))
                .unwrap_or_default();
        }
        if !next_path.is_empty() {
            truncated = true;
        }
        Ok((files, truncated))
    }

    fn fetch_repo_workflow_runs_by_sha(
        &self,
        acc: &GitAccountRecord,
        owner: &str,
        name: &str,
    ) -> HashMap<String, GhRunStatus> {
        let path = format!(
            "/repos/{}/{}/actions/runs?per_page=50",
            url_encode_path_segment(owner),
            url_encode_path_segment(name)
        );
        let Ok((resp, _, _)) =
            self.do_json::<GhWorkflowRunsResponse>(acc, "GET", &path, "", None, LIST_TIMEOUT)
        else {
            return HashMap::new();
        };

        let mut grouped: HashMap<String, Vec<(String, String, String)>> = HashMap::new();
        for run in resp.workflow_runs {
            let sha = run.head_sha.trim().to_string();
            if sha.is_empty() {
                continue;
            }
            grouped
                .entry(sha)
                .or_default()
                .push((run.name, run.status, run.conclusion));
        }

        let mut out = HashMap::with_capacity(grouped.len());
        for (sha, runs) in grouped {
            let mut seen_names = HashMap::new();
            let mut stages = Vec::new();
            let mut has_failed = false;
            let mut has_pending = false;
            let mut has_success = false;
            let mut raw_status = String::new();

            for (name, status, conclusion) in runs {
                let key = name.trim().to_ascii_lowercase();
                if seen_names.insert(key, ()).is_some() {
                    continue;
                }
                let mapped = map_github_check_status(&status, &conclusion);
                let raw = if !conclusion.is_empty() {
                    conclusion
                } else {
                    status
                };
                if raw_status.is_empty() {
                    raw_status = raw.clone();
                }
                match mapped.as_str() {
                    "failed" => has_failed = true,
                    "pending" => has_pending = true,
                    "success" => has_success = true,
                    _ => {}
                }
                stages.push(PullRequestStage {
                    stage: name,
                    status: mapped,
                    raw_status: raw,
                });
            }

            let ci_status = if has_failed {
                "failed"
            } else if has_pending {
                "pending"
            } else if has_success {
                "success"
            } else {
                "unknown"
            }
            .to_string();

            out.insert(
                sha,
                GhRunStatus {
                    ci_status,
                    raw_status,
                    stages,
                },
            );
        }
        out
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
        let base_url = if acc.base_url.trim().is_empty() {
            DEFAULT_GITHUB_BASE_URL
        } else {
            acc.base_url.trim()
        };
        let target_url = resolve_same_origin_url(base_url, path_or_url)
            .map_err(|e| GitForgeError::InvalidInput(redact_token(&e, &acc.token)))?;

        let mut headers = vec![
            ("Accept".to_string(), GITHUB_ACCEPT_HEADER.to_string()),
            (
                "X-GitHub-Api-Version".to_string(),
                GITHUB_API_VERSION.to_string(),
            ),
            ("User-Agent".to_string(), GITFORGE_USER_AGENT.to_string()),
        ];
        if !acc.token.trim().is_empty() {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", acc.token.trim()),
            ));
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

        Err(classify_github_error(&resp, &acc.token))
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

fn classify_github_error(resp: &GitForgeHttpResponse, secret: &str) -> GitForgeError {
    let slice = &resp.body[..resp.body.len().min(MAX_ERROR_BODY_BYTES)];
    let msg = extract_github_error_message(slice, resp.status);
    let clean = redact_token(&msg, secret);

    if resp.status == 401 {
        return GitForgeError::Unauthorized(clean);
    }
    if resp.status == 404 {
        return GitForgeError::NotFound(clean);
    }
    if resp.status == 405 || resp.status == 409 || resp.status == 422 {
        return GitForgeError::Conflict(clean);
    }
    if resp.status == 429 || is_github_rate_limited(resp, &clean) {
        let retry_after_secs = parse_retry_after_secs(resp);
        return GitForgeError::RateLimited {
            retry_after_secs,
            message: clean,
        };
    }
    if resp.status == 403 {
        return GitForgeError::Forbidden(clean);
    }
    GitForgeError::Upstream(format!("gitforge: github http {}: {clean}", resp.status))
}

fn is_github_rate_limited(resp: &GitForgeHttpResponse, message: &str) -> bool {
    if resp.status != 403 {
        return false;
    }
    if resp.header("x-ratelimit-remaining") == Some("0") {
        return true;
    }
    let lower = message.to_ascii_lowercase();
    lower.contains("rate limit") || lower.contains("secondary rate")
}

fn parse_retry_after_secs(resp: &GitForgeHttpResponse) -> u64 {
    if let Some(raw) = resp.header("retry-after")
        && let Ok(secs) = raw.trim().parse::<u64>()
    {
        return secs.max(1);
    }
    if let Some(raw) = resp.header("x-ratelimit-reset")
        && let Ok(reset_epoch) = raw.trim().parse::<i64>()
    {
        let now_secs = now_epoch_ms() / 1000;
        if reset_epoch > now_secs {
            return (reset_epoch - now_secs) as u64;
        }
    }
    60
}

fn extract_github_error_message(body: &[u8], status: u16) -> String {
    if let Ok(parsed) = serde_json::from_slice::<GhErrorResponse>(body) {
        let mut parts = Vec::new();
        if !parsed.message.trim().is_empty() {
            parts.push(parsed.message.trim().to_string());
        }
        for item in parsed.errors {
            if !item.message.trim().is_empty() {
                parts.push(item.message.trim().to_string());
            }
        }
        if !parts.is_empty() {
            return parts.join(": ");
        }
    }
    let raw = String::from_utf8_lossy(body).trim().to_string();
    if !raw.is_empty() {
        return raw;
    }
    format!("GitHub API error (HTTP {status})")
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

fn to_pull_request_summary(
    acc: &GitAccountRecord,
    repo: &WatchedRepo,
    pr: &GhPullRequest,
) -> PullRequestSummary {
    let state = if pr.merged || pr.merged_at.is_some() {
        "merged".to_string()
    } else if pr.state.eq_ignore_ascii_case("open") {
        "open".to_string()
    } else {
        "closed".to_string()
    };
    let cherry_pick_of_number = extract_cherry_pick_parent_number(
        GitProvider::Github,
        &pr.title,
        &pr.body,
        &pr.head.ref_name,
        pr.number,
    );
    PullRequestSummary {
        id: format!("{}#{}", repo.id, pr.number),
        watched_repo_id: repo.id.clone(),
        account_id: acc.id.clone(),
        provider: GitProvider::Github,
        repo_full_name: repo.full_name.clone(),
        number: pr.number,
        title: pr.title.clone(),
        state,
        draft: pr.draft,
        author: pr.user.login.clone(),
        author_avatar: pr.user.avatar_url.clone(),
        source_branch: pr.head.ref_name.clone(),
        target_branch: pr.base.ref_name.clone(),
        head_sha: pr.head.sha.clone(),
        merge_commit_sha: pr.merge_commit_sha.clone(),
        ci_status: String::new(),
        pipeline_status: String::new(),
        pipeline_stages: Vec::new(),
        mergeable: map_github_mergeable(pr.mergeable, &pr.mergeable_state),
        web_url: pr.html_url.clone(),
        created_at: parse_ts(&pr.created_at).unwrap_or(0),
        updated_at: parse_ts(&pr.updated_at).unwrap_or(0),
        merged_at: pr.merged_at.as_deref().and_then(parse_ts),
        cherry_pick_of_number,
        cherry_picks: Vec::new(),
        is_context_parent: false,
    }
}

fn apply_github_run_status_to_summary(
    summary: &mut PullRequestSummary,
    pr: &GhPullRequest,
    runs_by_sha: &HashMap<String, GhRunStatus>,
) {
    let sha = if summary.state == "merged" && !pr.merge_commit_sha.trim().is_empty() {
        pr.merge_commit_sha.trim()
    } else {
        pr.head.sha.trim()
    };
    if let Some(status) = runs_by_sha.get(sha) {
        summary.ci_status = status.ci_status.clone();
        summary.pipeline_status = status.raw_status.clone();
        summary.pipeline_stages = status.stages.clone();
    }
}

fn map_github_mergeable(mergeable: Option<bool>, mergeable_state: &str) -> String {
    match mergeable_state.trim().to_ascii_lowercase().as_str() {
        "dirty" => return "conflicting".to_string(),
        "blocked" | "behind" | "unstable" | "draft" => return "blocked".to_string(),
        "clean" | "has_hooks" => return "mergeable".to_string(),
        _ => {}
    }
    match mergeable {
        Some(true) => "mergeable".to_string(),
        Some(false) => "conflicting".to_string(),
        None => "unknown".to_string(),
    }
}

fn map_github_check_status(status: &str, conclusion: &str) -> String {
    if !status.eq_ignore_ascii_case("completed") {
        return "pending".to_string();
    }
    match conclusion.trim().to_ascii_lowercase().as_str() {
        "success" => "success".to_string(),
        "failure" | "timed_out" | "action_required" | "startup_failure" => "failed".to_string(),
        "neutral" | "skipped" | "cancelled" | "stale" => "neutral".to_string(),
        _ => "pending".to_string(),
    }
}

fn map_github_commit_status(state: &str) -> String {
    match state.trim().to_ascii_lowercase().as_str() {
        "success" => "success".to_string(),
        "failure" | "error" => "failed".to_string(),
        "pending" => "pending".to_string(),
        _ => "neutral".to_string(),
    }
}

fn aggregate_checks_ci_status(checks: &[PullRequestCheck]) -> String {
    if checks.is_empty() {
        return "unknown".to_string();
    }
    let mut has_failed = false;
    let mut has_pending = false;
    let mut has_success = false;
    for chk in checks {
        match chk.status.as_str() {
            "failed" => has_failed = true,
            "pending" => has_pending = true,
            "success" => has_success = true,
            _ => {}
        }
    }
    if has_failed {
        "failed".to_string()
    } else if has_pending {
        "pending".to_string()
    } else if has_success {
        "success".to_string()
    } else {
        "unknown".to_string()
    }
}

fn map_github_file_status(status: &str) -> DiffFileStatus {
    match status.trim().to_ascii_lowercase().as_str() {
        "added" => DiffFileStatus::Added,
        "removed" => DiffFileStatus::Deleted,
        "renamed" => DiffFileStatus::Renamed,
        _ => DiffFileStatus::Modified,
    }
}

fn is_same_github_repo(head: &GhBranchRef, base: &GhBranchRef) -> bool {
    match (&head.repo, &base.repo) {
        (Some(h), Some(b)) => {
            !h.full_name.trim().is_empty() && h.full_name.eq_ignore_ascii_case(b.full_name.trim())
        }
        _ => false,
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(7).collect()
}

fn parse_ts(raw: &str) -> Option<i64> {
    parse_flexible_timestamp_ms(raw)
}

#[derive(Debug, Clone)]
struct GhRunStatus {
    ci_status: String,
    raw_status: String,
    stages: Vec<PullRequestStage>,
}

#[derive(Debug, Default, Deserialize)]
struct GhUser {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    login: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    avatar_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhOrg {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    login: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhRepo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    full_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    default_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    html_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    clone_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    private: bool,
    #[serde(default)]
    allow_merge_commit: Option<bool>,
    #[serde(default)]
    allow_squash_merge: Option<bool>,
    #[serde(default)]
    allow_rebase_merge: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct GhBranchRef {
    #[serde(rename = "ref", default, deserialize_with = "deserialize_null_default")]
    ref_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sha: String,
    #[serde(default)]
    repo: Option<GhRepo>,
}

#[derive(Debug, Default, Deserialize)]
struct GhPullRequest {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    number: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    merged: bool,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    merge_commit_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    draft: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    html_url: String,
    #[serde(default)]
    mergeable: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    mergeable_state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    updated_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user: GhUser,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    head: GhBranchRef,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    base: GhBranchRef,
}

#[derive(Debug, Default, Deserialize)]
struct GhWorkflowRunsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    workflow_runs: Vec<GhWorkflowRun>,
}

#[derive(Debug, Default, Deserialize)]
struct GhWorkflowRun {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    head_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    conclusion: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhCommit {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    commit: GhCommitInner,
    #[serde(default)]
    author: Option<GhUser>,
}

#[derive(Debug, Default, Deserialize)]
struct GhCommitInner {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    author: GhCommitPerson,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    committer: GhCommitPerson,
}

#[derive(Debug, Default, Deserialize)]
struct GhCommitPerson {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    date: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhPRFile {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    filename: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    previous_filename: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    additions: usize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    deletions: usize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    patch: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhIssueComment {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    created_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user: GhUser,
}

#[derive(Debug, Default, Deserialize)]
struct GhReview {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    id: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    submitted_at: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    user: GhUser,
}

#[derive(Debug, Default, Deserialize)]
struct GhCheckRunsResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    check_runs: Vec<GhCheckRun>,
}

#[derive(Debug, Default, Deserialize)]
struct GhCheckRun {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    conclusion: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    html_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhCombinedStatusResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    statuses: Vec<GhStatusItem>,
}

#[derive(Debug, Default, Deserialize)]
struct GhStatusItem {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    context: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    state: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    target_url: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhMergeResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    merged: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    message: String,
}

#[derive(Debug, Default, Deserialize)]
struct GhErrorResponse {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    errors: Vec<GhErrorItem>,
}

#[derive(Debug, Default, Deserialize)]
struct GhErrorItem {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    message: String,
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
        seen: Mutex<Vec<GitForgeHttpRequest>>,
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
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    impl GitForgeHttpTransport for MockTransport {
        fn send(
            &self,
            request: GitForgeHttpRequest,
        ) -> Result<GitForgeHttpResponse, GitForgeError> {
            self.seen.lock().unwrap().push(request.clone());
            (self.handler)(&request)
        }
    }

    fn json_response(status: u16, body: &str, headers: Vec<(&str, &str)>) -> GitForgeHttpResponse {
        GitForgeHttpResponse {
            status,
            headers: headers
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
                .collect(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn sample_account() -> GitAccountRecord {
        GitAccountRecord {
            id: "acc-gh".to_string(),
            provider: GitProvider::Github,
            label: "GH".to_string(),
            base_url: "https://api.github.com".to_string(),
            web_url: "https://github.com".to_string(),
            username: "octocat".to_string(),
            token: "ghp_secret_abc".to_string(),
            ..Default::default()
        }
    }

    fn sample_repo() -> WatchedRepo {
        WatchedRepo {
            id: "repo-1".to_string(),
            account_id: "acc-gh".to_string(),
            provider: GitProvider::Github,
            full_name: "acme/app".to_string(),
            notify_new_pr: true,
            ..Default::default()
        }
    }

    #[test]
    fn github_list_open_prs_supports_etag_304_and_redacts_token_on_error() {
        let transport = MockTransport::new(|req| {
            if req.url.contains("/pulls?state=open") {
                if req
                    .headers
                    .iter()
                    .any(|(k, v)| k == "If-None-Match" && v == "\"etag-1\"")
                {
                    return Ok(json_response(304, "", vec![("etag", "\"etag-1\"")]));
                }
                return Ok(json_response(
                    200,
                    r#"[{"number":7,"title":"Fix bug","state":"open","draft":false,"body":"","html_url":"https://github.com/acme/app/pull/7","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice"},"head":{"ref":"fix/bug","sha":"11112222"},"base":{"ref":"main","sha":"00001111"}}]"#,
                    vec![("etag", "\"etag-1\"")],
                ));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_response(
                    200,
                    r#"{"workflow_runs":[{"name":"CI","head_sha":"11112222","status":"completed","conclusion":"success"}]}"#,
                    vec![],
                ));
            }
            Ok(json_response(
                401,
                r#"{"message":"Bad credentials for ghp_secret_abc"}"#,
                vec![],
            ))
        });

        let provider = GitHubProvider::new(transport);
        let acc = sample_account();
        let repo = sample_repo();

        let first = provider.list_open_prs(&acc, &repo, "").unwrap();
        assert!(!first.not_modified);
        assert_eq!(first.etag, "\"etag-1\"");
        assert_eq!(first.prs.len(), 1);
        assert_eq!(first.prs[0].ci_status, "success");

        let second = provider.list_open_prs(&acc, &repo, "\"etag-1\"").unwrap();
        assert!(second.not_modified);

        let err = provider.verify_account(&acc).unwrap_err();
        assert!(err.is_unauthorized());
        assert!(!err.to_string().contains("ghp_secret_abc"));
        assert!(err.to_string().contains("[REDACTED]"));
    }

    #[test]
    fn github_get_pr_detail_parses_patches_reviews_and_checks() {
        let transport = MockTransport::new(|req| {
            if req.url.ends_with("/pulls/7") {
                return Ok(json_response(
                    200,
                    r#"{"number":7,"title":"Add feature","state":"open","draft":false,"body":"Details","html_url":"https://github.com/acme/app/pull/7","mergeable":true,"mergeable_state":"clean","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice"},"head":{"ref":"feat/x","sha":"aaaa1111","repo":{"full_name":"acme/app"}},"base":{"ref":"main","sha":"bbbb2222","repo":{"full_name":"acme/app"}}}"#,
                    vec![],
                ));
            }
            if req.url.contains("/pulls/7/commits") {
                return Ok(json_response(
                    200,
                    r#"[{"sha":"aaaa1111bbbb","commit":{"message":"feat: x","author":{"name":"Alice","date":"2026-12-10T01:05:00Z"}},"author":{"login":"alice"}}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/pulls/7/files") {
                return Ok(json_response(
                    200,
                    r#"[{"filename":"src/lib.rs","status":"modified","additions":1,"deletions":1,"patch":"@@ -1,2 +1,2 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n"}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/issues/7/comments") {
                return Ok(json_response(
                    200,
                    r#"[{"id":10,"body":"Nice!","created_at":"2026-12-10T01:10:00Z","user":{"login":"bob"}}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/pulls/7/reviews") {
                return Ok(json_response(
                    200,
                    r#"[{"id":20,"state":"APPROVED","body":"LGTM","submitted_at":"2026-12-10T01:20:00Z","user":{"login":"octocat"}}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/check-runs") {
                return Ok(json_response(
                    200,
                    r#"{"check_runs":[{"name":"cargo test","status":"completed","conclusion":"success","html_url":"https://github.com/runs/1"}]}"#,
                    vec![],
                ));
            }
            if req.url.contains("/status") {
                return Ok(json_response(200, r#"{"statuses":[]}"#, vec![]));
            }
            if req.url.ends_with("/repos/acme/app") {
                return Ok(json_response(
                    200,
                    r#"{"full_name":"acme/app","allow_merge_commit":true,"allow_squash_merge":true,"allow_rebase_merge":false}"#,
                    vec![],
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#, vec![]))
        });

        let provider = GitHubProvider::new(transport);
        let bundle = provider
            .get_pr_detail(&sample_account(), &sample_repo(), 7)
            .unwrap();
        assert_eq!(bundle.detail.approved_count, 1);
        assert!(bundle.detail.approved_by_me);
        assert_eq!(bundle.detail.summary.ci_status, "success");
        assert_eq!(bundle.detail.allowed_merge_methods, vec!["merge", "squash"]);
        assert!(bundle.detail.can_delete_source_branch);
        assert_eq!(bundle.detail.files.len(), 1);
        let patch = bundle.file_patches.get("src/lib.rs").unwrap();
        assert_eq!(patch.hunks.len(), 1);
        assert_eq!(patch.additions, 1);
        assert_eq!(patch.deletions, 1);
    }

    #[test]
    fn github_list_open_prs_and_detail_handle_null_fields() {
        let transport = MockTransport::new(|req| {
            if req.url.contains("/pulls?state=open") {
                return Ok(json_response(
                    200,
                    r#"[{"number":9,"title":"Null test","state":"open","draft":false,"body":null,"merge_commit_sha":null,"mergeable":null,"mergeable_state":null,"html_url":"https://github.com/acme/app/pull/9","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice","avatar_url":null},"head":{"ref":"feat/n","sha":"11112222","repo":{"full_name":"acme/app","default_branch":null}},"base":{"ref":"main","sha":"00001111","repo":{"full_name":"acme/app","default_branch":null}}}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/actions/runs") {
                return Ok(json_response(
                    200,
                    r#"{"workflow_runs":[{"name":"CI","head_sha":"11112222","status":"in_progress","conclusion":null}]}"#,
                    vec![],
                ));
            }
            if req.url.ends_with("/pulls/9") {
                return Ok(json_response(
                    200,
                    r#"{"number":9,"title":"Null test","state":"open","draft":false,"body":null,"merge_commit_sha":null,"mergeable":null,"mergeable_state":null,"html_url":"https://github.com/acme/app/pull/9","created_at":"2026-12-10T01:00:00Z","updated_at":"2026-12-10T02:00:00Z","user":{"login":"alice","avatar_url":null},"head":{"ref":"feat/n","sha":"11112222","repo":{"full_name":"acme/app","default_branch":null}},"base":{"ref":"main","sha":"00001111","repo":{"full_name":"acme/app","default_branch":null}}}"#,
                    vec![],
                ));
            }
            if req.url.contains("/pulls/9/files") {
                return Ok(json_response(
                    200,
                    r#"[{"filename":"bin.dat","previous_filename":null,"status":"added","additions":0,"deletions":0,"patch":null}]"#,
                    vec![],
                ));
            }
            if req.url.contains("/pulls/9/commits")
                || req.url.contains("/issues/9/comments")
                || req.url.contains("/pulls/9/reviews")
            {
                return Ok(json_response(200, "[]", vec![]));
            }
            if req.url.contains("/check-runs") {
                return Ok(json_response(
                    200,
                    r#"{"check_runs":[{"name":"build","status":"in_progress","conclusion":null,"html_url":null}]}"#,
                    vec![],
                ));
            }
            if req.url.contains("/status") {
                return Ok(json_response(
                    200,
                    r#"{"statuses":[{"context":"ci","state":"pending","target_url":null}]}"#,
                    vec![],
                ));
            }
            if req.url.ends_with("/repos/acme/app") {
                return Ok(json_response(
                    200,
                    r#"{"full_name":"acme/app","default_branch":null,"html_url":null,"private":null}"#,
                    vec![],
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#, vec![]))
        });

        let provider = GitHubProvider::new(transport);
        let open = provider
            .list_open_prs(&sample_account(), &sample_repo(), "")
            .unwrap();
        assert_eq!(open.prs.len(), 1);
        assert_eq!(open.prs[0].merge_commit_sha, "");
        assert_eq!(open.prs[0].author_avatar, "");

        let bundle = provider
            .get_pr_detail(&sample_account(), &sample_repo(), 9)
            .unwrap();
        assert_eq!(bundle.detail.body, "");
        assert_eq!(bundle.detail.summary.merge_commit_sha, "");
        assert_eq!(bundle.detail.files.len(), 1);
    }

    #[test]
    fn github_list_namespaces_and_create_repo_user_and_org() {
        let transport = MockTransport::new(|req| {
            if req.method == "GET" && req.url.ends_with("/user") {
                return Ok(json_response(200, r#"{"login":"octocat"}"#, vec![]));
            }
            if req.method == "GET" && req.url.contains("/user/orgs") {
                return Ok(json_response(200, r#"[{"login":"acme"}]"#, vec![]));
            }
            if req.method == "POST" && req.url.ends_with("/user/repos") {
                return Ok(json_response(
                    201,
                    r#"{"full_name":"octocat/demo","default_branch":"main","html_url":"https://github.com/octocat/demo","clone_url":"https://github.com/octocat/demo.git","private":true}"#,
                    vec![],
                ));
            }
            if req.method == "POST" && req.url.ends_with("/orgs/acme/repos") {
                return Ok(json_response(
                    201,
                    r#"{"full_name":"acme/team-app","default_branch":"main","html_url":"https://github.com/acme/team-app","clone_url":"https://github.com/acme/team-app.git","private":false}"#,
                    vec![],
                ));
            }
            Ok(json_response(404, r#"{"message":"not found"}"#, vec![]))
        });

        let provider = GitHubProvider::new(transport);
        let acc = sample_account();

        let ns = provider.list_namespaces(&acc).unwrap();
        assert_eq!(ns.len(), 2);
        assert_eq!(ns[0].kind, "user");
        assert_eq!(ns[1].full_path, "acme");
        assert_eq!(ns[1].kind, "org");

        let user_repo = provider
            .create_repo(
                &acc,
                &CreateRemoteRepoInput {
                    name: "demo".to_string(),
                    description: "My demo".to_string(),
                    private: true,
                    namespace: String::new(),
                    auto_init: true,
                    watch: true,
                },
            )
            .unwrap();
        assert_eq!(user_repo.full_name, "octocat/demo");
        assert_eq!(user_repo.clone_url, "https://github.com/octocat/demo.git");
        assert!(user_repo.private);

        let org_repo = provider
            .create_repo(
                &acc,
                &CreateRemoteRepoInput {
                    name: "team-app".to_string(),
                    description: String::new(),
                    private: false,
                    namespace: "acme".to_string(),
                    auto_init: false,
                    watch: false,
                },
            )
            .unwrap();
        assert_eq!(org_repo.full_name, "acme/team-app");
        assert!(!org_repo.private);
    }
}
