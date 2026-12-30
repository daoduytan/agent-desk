use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_desk_core::coding_agents::is_integrated_coding_agent;
use agent_desk_core::gitdiff::{DiffLine, DiffLineType};
use agent_desk_core::gitforge::models::PRCreateInput;
use agent_desk_core::gitforge::{
    CreateRemoteRepoInput, GitAccountPublic, GitForgeError, GitProvider, PRAgentReviewContextMode,
    PRAgentReviewRun, PRAgentReviewStatus, PRCherryPickInput, PRDraftComment, PRDraftCommentSource,
    PRDraftSeverity, PRMergeInput, PRReviewDraft, PRReviewInput, PRReviewSubmitResult,
    PRReviewVerdict, PullRequestDetail, PullRequestReviewThread, PullRequestSummary,
    ReviewLineSide, prepare_review_submission_payload, redact_token,
};
use agent_desk_core::models::{AgentType, SessionWorktreeInfo};
use agent_desk_core::review_prompt::ReviewFocusPreset;
use agent_desk_server::PRAgentReviewRequest;
use gpui::{
    Context, Div, FontWeight, MouseButton, MouseDownEvent, Rgba, SharedString, Stateful, Window,
    div, prelude::*, px, rgb,
};

use crate::gitforge_state::{
    GitForgeAccountsTab, GitForgeDetailTab, GitForgeInlineComposerState, GitForgePrStateFilter,
    GitForgeReviewMode, GitForgeUiState, author_initial, can_quick_merge_pr,
    normalize_pr_body_markdown, parse_cli_token_args, pr_number_prefix, short_repo_name,
};
use crate::icons::{IconName, icon};
use crate::markdown::{MarkdownRenderCtx, render_markdown_with_ctx};
use crate::shell_layout::ResizeColumn;
use crate::state::{ActiveModal, ChatViewMode, WorkspaceState, format_relative_time};
use crate::theme::ContentSurfaces;
use crate::ui_kit;
use crate::view::{AgentDeskView, rgb_alpha};

const PR_REVIEW_FOCUS_PRESETS: [ReviewFocusPreset; 4] = [
    ReviewFocusPreset::BugsAndSecurity,
    ReviewFocusPreset::MaintainabilityAndStyle,
    ReviewFocusPreset::TestsAndEdgeCases,
    ReviewFocusPreset::Custom,
];

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn short_commit_sha(sha: &str) -> String {
    sha.trim().chars().take(7).collect()
}

fn diff_line_anchor(line: &DiffLine) -> Option<(u32, ReviewLineSide)> {
    match line.line_type {
        DiffLineType::Del => (line.old_line > 0).then_some((line.old_line, ReviewLineSide::Old)),
        DiffLineType::Add => (line.new_line > 0).then_some((line.new_line, ReviewLineSide::New)),
        DiffLineType::Context => {
            if line.new_line > 0 {
                Some((line.new_line, ReviewLineSide::New))
            } else if line.old_line > 0 {
                Some((line.old_line, ReviewLineSide::Old))
            } else {
                None
            }
        }
    }
}

fn diff_line_anchors(line: &DiffLine) -> Vec<(u32, ReviewLineSide)> {
    let mut out = Vec::with_capacity(2);
    if let Some(primary) = diff_line_anchor(line) {
        out.push(primary);
    }
    if line.line_type == DiffLineType::Context && line.old_line > 0 {
        let old_anchor = (line.old_line, ReviewLineSide::Old);
        if !out.contains(&old_anchor) {
            out.push(old_anchor);
        }
    }
    out
}

fn draft_severity_badge(severity: PRDraftSeverity) -> (u32, &'static str) {
    match severity {
        PRDraftSeverity::Info => (0x38bdf8, "info"),
        PRDraftSeverity::Suggestion => (0x22c55e, "suggestion"),
        PRDraftSeverity::Warning => (0xf59e0b, "warning"),
        PRDraftSeverity::Critical => (0xef4444, "critical"),
    }
}

fn thread_resolve_target_id(thread: &PullRequestReviewThread) -> String {
    thread
        .graphql_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| thread.id.trim())
        .to_string()
}

fn format_file_thread_badge(unresolved: usize, resolved: usize) -> Option<String> {
    let total = unresolved.saturating_add(resolved);
    if total == 0 {
        return None;
    }
    if unresolved > 0 && resolved > 0 {
        Some(format!("{total} threads ({unresolved} open)"))
    } else if unresolved > 0 {
        Some(if unresolved == 1 {
            "1 thread".to_string()
        } else {
            format!("{unresolved} threads")
        })
    } else {
        Some(if resolved == 1 {
            "1 resolved".to_string()
        } else {
            format!("{resolved} resolved")
        })
    }
}

fn format_file_draft_badge(draft_comments: usize) -> Option<String> {
    if draft_comments == 0 {
        return None;
    }
    Some(if draft_comments == 1 {
        "1 draft".to_string()
    } else {
        format!("{draft_comments} drafts")
    })
}

fn normalize_diff_review_path(path: &str) -> &str {
    path.trim().trim_start_matches("./")
}

fn is_inline_composer_anchored_to(
    composer: &GitForgeInlineComposerState,
    file_path: &str,
    line: u32,
    side: ReviewLineSide,
) -> bool {
    let norm_target = normalize_diff_review_path(file_path);
    if norm_target.is_empty() {
        return false;
    }
    let norm_composer = normalize_diff_review_path(&composer.file_path);
    norm_composer == norm_target && composer.line == line && composer.side == side
}

fn should_reload_detail_after_draft_refresh(
    prev: Option<&PRReviewDraft>,
    next: Option<&PRReviewDraft>,
) -> bool {
    let Some(next_run) = next.and_then(|d| d.agent_run.as_ref()) else {
        return false;
    };
    if next_run.status != PRAgentReviewStatus::Completed {
        return false;
    }
    if let Some(prev_run) = prev.and_then(|d| d.agent_run.as_ref())
        && prev_run.status == PRAgentReviewStatus::Completed
    {
        if !prev_run.run_id.trim().is_empty() && !next_run.run_id.trim().is_empty() {
            return prev_run.run_id != next_run.run_id;
        }
        return prev_run.finished_at != next_run.finished_at;
    }
    true
}

fn format_review_draft_chip(
    total: usize,
    included: usize,
    human_count: usize,
    agent_count: usize,
) -> String {
    if total > 0 && included < total {
        format!("Draft: {total} ({included} included) · Human {human_count} · Agent {agent_count}")
    } else {
        format!("Draft: {total} · Human {human_count} · Agent {agent_count}")
    }
}

struct AgentReviewStatusView {
    label: String,
    color_hex: u32,
    context_badge: &'static str,
    can_cancel: bool,
    session_id: Option<String>,
    error_text: Option<String>,
}

fn build_agent_review_status_view(run: &PRAgentReviewRun) -> AgentReviewStatusView {
    let agent_name = run.agent_type.display_name();
    let (label, color_hex, can_cancel) = match run.status {
        PRAgentReviewStatus::Running => (format!("{agent_name} reviewing..."), 0xf59e0b, true),
        PRAgentReviewStatus::Completed => {
            (format!("{agent_name} review complete"), 0x22c55e, false)
        }
        PRAgentReviewStatus::Failed => (format!("{agent_name} review failed"), 0xef4444, false),
        PRAgentReviewStatus::Cancelled => {
            (format!("{agent_name} review cancelled"), 0x71717a, false)
        }
    };
    let context_badge = run.context_mode.as_str();
    let session_id = {
        let trimmed = run.session_id.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let error_text = (run.status == PRAgentReviewStatus::Failed && !run.error.trim().is_empty())
        .then(|| run.error.trim().to_string());
    AgentReviewStatusView {
        label,
        color_hex,
        context_badge,
        can_cancel,
        session_id,
        error_text,
    }
}

fn resolve_pr_agent_review_defaults(state: &WorkspaceState) -> (Option<String>, Option<String>) {
    let default_agent = if state.is_agent_enabled(&state.coding_agent_settings.default_agent) {
        Some(state.coding_agent_settings.default_agent.clone())
    } else {
        state.enabled_agents().into_iter().next()
    };
    let Some(agent) = default_agent else {
        return (None, None);
    };
    let default_model = state.default_model_id_for_agent(&agent);
    (Some(agent.as_str().to_string()), default_model)
}

fn validate_and_build_pr_agent_review_request(
    state: &WorkspaceState,
) -> Result<PRAgentReviewRequest, String> {
    state
        .gitforge
        .can_submit_agent_review()
        .map_err(str::to_string)?;
    let modal = state
        .gitforge
        .agent_review_modal
        .as_ref()
        .ok_or_else(|| "No agent review modal is open".to_string())?;
    let agent_raw = modal.agent.as_deref().unwrap_or("");
    let Some(agent_type) = AgentType::from_non_empty_str(agent_raw) else {
        return Err("Select a valid coding agent.".to_string());
    };
    if !is_integrated_coding_agent(&agent_type) {
        return Err("Select a valid coding agent.".to_string());
    }
    if !state.is_agent_enabled(&agent_type) {
        return Err(format!(
            "{} is disabled in Settings.",
            agent_type.display_name()
        ));
    }
    let resolved_model = match modal
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(_model_id) if matches!(agent_type, AgentType::Other(_)) => None,
        Some(model_id) => {
            let models = state.models_for_agent(&agent_type);
            if !models.is_empty()
                && !models.iter().any(|m| m.id == model_id)
                && state.default_model_id_for_agent(&agent_type).as_deref() != Some(model_id)
            {
                return Err(format!(
                    "Model '{model_id}' is not available for {}.",
                    agent_type.display_name()
                ));
            }
            Some(model_id.to_string())
        }
        None => None,
    };
    let trimmed_extra = modal.extra_instructions.trim();
    let extra_instructions = (!trimmed_extra.is_empty()).then(|| trimmed_extra.to_string());
    Ok(PRAgentReviewRequest {
        agent_type: Some(agent_type.as_str().to_string()),
        model: resolved_model,
        focus_preset: modal.focus_preset,
        extra_instructions,
    })
}

fn build_gitforge_review_submission_input(
    gf: &GitForgeUiState,
) -> Result<PRReviewInput, &'static str> {
    gf.can_submit_review()?;
    let modal = gf
        .submit_review_modal
        .as_ref()
        .ok_or("No submit review modal is open")?;
    let detail_head_sha = gf
        .detail
        .as_ref()
        .map(|d| d.summary.head_sha.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if let Some(draft) = gf.review_draft.as_ref() {
        let mut prepared = prepare_review_submission_payload(
            draft,
            Some(modal.verdict),
            Some(&modal.overall_body_draft),
        );
        prepared.input.clear_draft = true;
        if detail_head_sha.is_some() {
            prepared.input.commit_sha = detail_head_sha;
        }
        Ok(prepared.input)
    } else {
        Ok(PRReviewInput {
            action: modal.verdict.as_str().to_string(),
            body: modal.overall_body_draft.trim().to_string(),
            commit_sha: detail_head_sha,
            comments: Vec::new(),
            clear_draft: true,
        })
    }
}

fn format_review_submit_outcome(
    verdict: PRReviewVerdict,
    provider: GitProvider,
    number: i64,
    result: &PRReviewSubmitResult,
) -> (Option<String>, Option<String>) {
    let verdict_label = match verdict {
        PRReviewVerdict::Approve => "Approved",
        PRReviewVerdict::RequestChanges => "Requested changes",
        PRReviewVerdict::Comment => "Submitted review",
    };
    let prefix = pr_number_prefix(provider);
    let has_partial_or_warning =
        !result.ok || !result.failed_comment_ids.is_empty() || !result.warning.trim().is_empty();
    if has_partial_or_warning {
        let warning_msg = if !result.warning.trim().is_empty() {
            result.warning.trim().to_string()
        } else {
            let count = result.failed_comment_ids.len();
            format!(
                "{count} inline comment{} failed to submit and {} kept in your draft.",
                if count == 1 { "" } else { "s" },
                if count == 1 { "was" } else { "were" }
            )
        };
        let notice = (result.ok || !result.submitted_comment_ids.is_empty()).then(|| {
            format!(
                "{verdict_label} on {prefix}{number} with warnings ({} posted, {} failed).",
                result.submitted_comment_ids.len(),
                result.failed_comment_ids.len()
            )
        });
        (notice, Some(warning_msg))
    } else {
        let mut details = Vec::new();
        if !result.submitted_comment_ids.is_empty() {
            let count = result.submitted_comment_ids.len();
            details.push(format!(
                "{count} inline comment{}",
                if count == 1 { "" } else { "s" }
            ));
        }
        if result.folded_out_of_diff_count > 0 {
            details.push(format!(
                "{} folded into summary",
                result.folded_out_of_diff_count
            ));
        }
        let notice = if details.is_empty() {
            format!("{verdict_label} on {prefix}{number}.")
        } else {
            format!(
                "{verdict_label} on {prefix}{number} ({}).",
                details.join(", ")
            )
        };
        (Some(notice), None)
    }
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn pr_display_timestamp(pr: &PullRequestSummary) -> i64 {
    if let Some(merged) = pr.merged_at
        && merged > 0
    {
        return merged;
    }
    if pr.updated_at > 0 {
        pr.updated_at
    } else {
        pr.created_at
    }
}

fn is_safe_http_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open_external_url_safe(raw: &str) {
    let trimmed = raw.trim();
    if !is_safe_http_url(trimmed) {
        return;
    }
    let _ = Command::new("open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn ci_badge_color(status: &str) -> (u32, &'static str) {
    match status.to_ascii_lowercase().as_str() {
        "success" => (0x22c55e, "CI passed"),
        "failed" => (0xef4444, "CI failed"),
        "pending" => (0xf59e0b, "CI running"),
        "neutral" => (0x71717a, "CI skipped"),
        _ => (0x71717a, ""),
    }
}

fn state_badge_color(state: &str, draft: bool) -> (u32, &'static str) {
    if draft {
        return (0x71717a, "Draft");
    }
    match state.to_ascii_lowercase().as_str() {
        "open" => (0x22c55e, "Open"),
        "merged" => (0xa855f7, "Merged"),
        "closed" => (0xef4444, "Closed"),
        _ => (0x71717a, "Other"),
    }
}

impl AgentDeskView {
    pub(crate) fn sync_gitforge_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { mgr.state_snapshot() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.apply_snapshot(snap);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn clear_gitforge_sensitive_inputs(&mut self, cx: &mut Context<Self>) {
        self.state.gitforge.clear_sensitive_drafts();
        self.gf_account_token_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
    }

    pub(crate) fn open_pull_requests_view(&mut self, refresh: bool, cx: &mut Context<Self>) {
        self.state.set_chat_view_mode(ChatViewMode::PullRequests);
        self.sync_gitforge_snapshot(cx);
        self.load_gitforge_prs(refresh, cx);
        cx.notify();
    }

    /// Switches to the Pull Requests view (`ChatViewMode::PullRequests`) and prefills the
    /// PR/MR creation form from an isolated git worktree session.
    pub(crate) fn open_create_pr_from_worktree_session(
        &mut self,
        wt: SessionWorktreeInfo,
        session_title: String,
        cx: &mut Context<Self>,
    ) {
        let mut source_branch = wt.worktree_branch.trim().to_string();
        if source_branch.is_empty()
            && !wt.worktree_path.trim().is_empty()
            && let Ok((branch, _dirty)) = agent_desk_core::worktree::current_branch_and_dirty(
                std::path::Path::new(wt.worktree_path.trim()),
            )
            && branch != "HEAD"
        {
            source_branch = branch;
        }

        let matched_repo_id = self.match_watched_repo_for_path(&wt.repo_root);
        self.state.gitforge.open_create_pr_from_worktree(
            &session_title,
            &wt.repo_root,
            &wt.worktree_path,
            &source_branch,
            &wt.base_branch,
            matched_repo_id,
        );

        if let Some(form) = self.state.gitforge.create_pr_form.clone() {
            self.gf_create_pr_title_input.update(cx, |input, cx| {
                input.restore_text(form.title_draft, cx);
            });
            self.gf_create_pr_target_input.update(cx, |input, cx| {
                input.restore_text(form.target_branch, cx);
            });
            self.gf_create_pr_body_input.update(cx, |input, cx| {
                input.restore_text(form.body_draft, cx);
            });
        }

        self.state
            .git_panel
            .set_active_tab(crate::git_panel_state::GitSubTab::PullRequests);
        self.open_pull_requests_view(false, cx);
    }

    fn match_watched_repo_for_path(&self, repo_root: &str) -> Option<String> {
        let root = repo_root.trim();
        if root.is_empty() {
            return None;
        }
        let remote_out = Command::new("git")
            .args(["-C", root, "remote", "get-url", "origin"])
            .output()
            .ok()?;
        if !remote_out.status.success() {
            return None;
        }
        let remote_url = String::from_utf8_lossy(&remote_out.stdout);
        let full_name = crate::feature_state::normalize_remote_repo_full_name(&remote_url)?;
        self.state
            .gitforge
            .watched_repos
            .iter()
            .find(|r| r.full_name.eq_ignore_ascii_case(&full_name))
            .map(|r| r.id.clone())
    }

    pub(crate) fn close_gitforge_create_pr_form(&mut self, cx: &mut Context<Self>) {
        self.state.gitforge.close_create_pr_form();
        self.gf_create_pr_title_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.gf_create_pr_target_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.gf_create_pr_body_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        cx.notify();
    }

    pub(crate) fn submit_gitforge_create_pr(&mut self, cx: &mut Context<Self>) {
        if let Err(reason) = self.state.gitforge.can_submit_create_pr() {
            if let Some(form) = self.state.gitforge.create_pr_form.as_mut() {
                form.error = Some(reason.to_string());
            }
            cx.notify();
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            if let Some(form) = self.state.gitforge.create_pr_form.as_mut() {
                form.error = Some("Embedded server is not ready.".to_string());
            }
            cx.notify();
            return;
        };
        let Some(form) = self.state.gitforge.create_pr_form.as_mut() else {
            return;
        };
        let Some(repo_id) = form.repo_id.clone() else {
            return;
        };
        form.busy = true;
        form.error = None;

        let worktree_path = if !form.worktree_path.trim().is_empty() {
            form.worktree_path.trim().to_string()
        } else {
            form.repo_root.trim().to_string()
        };
        let push_before_create = form.push_before_create;
        let head = form.source_branch.trim().to_string();
        let base = form.target_branch.trim().to_string();
        let title = form.title_draft.trim().to_string();
        let body = form.body_draft.clone();
        let draft = form.draft;
        let provider = self
            .state
            .gitforge
            .watched_repos
            .iter()
            .find(|r| r.id == repo_id)
            .map(|r| r.provider)
            .unwrap_or(GitProvider::Github);
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if push_before_create && !worktree_path.is_empty() {
                        let push_out = Command::new("git")
                            .args(["-C", &worktree_path, "push", "-u", "origin", &head])
                            .output()
                            .map_err(|e| format!("Failed to run git push: {e}"))?;
                        if !push_out.status.success() {
                            let stderr = String::from_utf8_lossy(&push_out.stderr);
                            return Err(format!("git push failed: {}", stderr.trim()));
                        }
                    }
                    mgr.create_pr(
                        &repo_id,
                        &PRCreateInput {
                            title,
                            body,
                            head_branch: head,
                            base_branch: base,
                            draft,
                        },
                    )
                    .map_err(|e| e.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(created) => {
                        view.close_gitforge_create_pr_form(cx);
                        let prefix = pr_number_prefix(provider);
                        view.state.gitforge.notice = Some(format!(
                            "Created {prefix}{}: {}",
                            created.number, created.html_url
                        ));
                        view.load_gitforge_prs(true, cx);
                    }
                    Err(err_msg) => {
                        if let Some(f) = view.state.gitforge.create_pr_form.as_mut() {
                            f.busy = false;
                            f.error = Some(err_msg);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_gitforge_prs(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.list_error =
                Some("Embedded server is not running; unable to load PR / MR list.".to_string());
            cx.notify();
            return;
        };
        let repo_id = self.state.gitforge.repo_filter_id.clone();
        let state_str = self.state.gitforge.state_filter.as_api_str().to_string();
        self.state.gitforge.list_loading = true;
        self.state.gitforge.list_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let list = mgr.list_prs(repo_id.as_deref(), &state_str, refresh);
                    let snap = mgr.state_snapshot();
                    (list, snap)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.list_loading = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(items) => {
                        view.state.gitforge.prs = items;
                    }
                    Err(err) => {
                        view.state.gitforge.list_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn select_gitforge_pr(
        &mut self,
        repo_id: String,
        number: i64,
        cx: &mut Context<Self>,
    ) {
        let changing_pr =
            self.state.gitforge.selected_pr.as_ref() != Some(&(repo_id.clone(), number));
        self.state.gitforge.selected_pr = Some((repo_id.clone(), number));
        if changing_pr {
            self.state.gitforge.detail = None;
            self.state.gitforge.clear_pr_review_state();
        } else {
            self.state.gitforge.close_inline_composer();
            self.state.gitforge.close_thread_reply();
        }
        self.state.gitforge.detail_tab = GitForgeDetailTab::Overview;
        self.state.gitforge.expanded_file = None;
        self.state.gitforge.file_diffs.clear();
        self.state.gitforge.comment_draft.clear();
        self.gf_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.gf_inline_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.gf_thread_reply_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.load_gitforge_pr_detail(repo_id, number, cx);
    }

    pub(crate) fn load_gitforge_pr_detail(
        &mut self,
        repo_id: String,
        number: i64,
        cx: &mut Context<Self>,
    ) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.load_gitforge_review_draft(repo_id.clone(), number, false, cx);
        self.state.gitforge.detail_loading = true;
        self.state.gitforge.detail_error = None;
        cx.notify();

        let repo_id_check = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.get_pr_detail(&repo_id, number) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id_check, number)) {
                    return;
                }
                view.state.gitforge.detail_loading = false;
                match res {
                    Ok(detail) => {
                        view.state.gitforge.detail = Some(detail);
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_gitforge_review_draft(
        &mut self,
        repo_id: String,
        number: i64,
        reload_detail_on_agent_complete: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.draft_loading = true;
        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.get_review_draft(&repo_id_bg, number) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id.clone(), number)) {
                    return;
                }
                view.state.gitforge.draft_loading = false;
                match res {
                    Ok(next_draft) => {
                        let should_reload_detail = reload_detail_on_agent_complete
                            && should_reload_detail_after_draft_refresh(
                                view.state.gitforge.review_draft.as_ref(),
                                next_draft.as_ref(),
                            );
                        view.state.gitforge.review_draft = next_draft;
                        if should_reload_detail {
                            view.load_gitforge_pr_detail(repo_id, number, cx);
                        }
                    }
                    Err(err) => {
                        if !reload_detail_on_agent_complete
                            && view.state.gitforge.detail_error.is_none()
                        {
                            view.state.gitforge.detail_error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn revalidate_gitforge_review_draft(&mut self, cx: &mut Context<Self>) {
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        if self.state.gitforge.draft_saving {
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.detail_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };
        self.state.gitforge.draft_saving = true;
        self.state.gitforge.detail_error = None;
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.revalidate_review_draft(&repo_id_bg, number) })
                .await;

            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id.clone(), number)) {
                    return;
                }
                view.state.gitforge.draft_saving = false;
                match res {
                    Ok(opt_draft) => {
                        view.state.gitforge.review_draft = opt_draft;
                        let (_, _, _, _, out_of_diff_included) = view.state.gitforge.draft_counts();
                        view.state.gitforge.notice = Some(if out_of_diff_included > 0 {
                            format!(
                                "Re-validated review draft against new diff ({out_of_diff_included} included comment{} outside diff will be folded into summary).",
                                if out_of_diff_included == 1 { "" } else { "s" }
                            )
                        } else {
                            "Re-validated review draft against new diff.".to_string()
                        });
                        view.state.gitforge.file_diffs.clear();
                        view.load_gitforge_pr_detail(repo_id, number, cx);
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_agent_review_session(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sid = session_id.trim().to_string();
        if sid.is_empty() {
            return;
        }
        let sid_for_select = sid.clone();
        self.update_selection_and_notify(cx, move |state| {
            state.select_session_from_spotlight(&sid_for_select);
            state.set_chat_view_mode(ChatViewMode::Chat);
        });
        if !self.state.snapshot.sessions.iter().any(|s| s.id == sid)
            && !self.state.synthetic_sessions.contains_key(&sid)
        {
            self.trigger_background_reload(false, cx);
        }
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn cancel_gitforge_agent_review(&mut self, cx: &mut Context<Self>) {
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        if self.state.gitforge.action_busy {
            return;
        }
        let Some(server) = self.server_handle.clone() else {
            self.state.gitforge.detail_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };
        self.state.gitforge.action_busy = true;
        self.state.gitforge.detail_error = None;
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { server.cancel_pr_agent_review(&repo_id_bg, number) })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.action_busy = false;
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id, number)) {
                    cx.notify();
                    return;
                }
                match res {
                    Ok(draft) => {
                        view.state.gitforge.review_draft = Some(draft);
                        view.state.gitforge.notice =
                            Some("Cancelled agent code review.".to_string());
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_agent_review_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.gitforge.selected_pr.is_none() {
            return;
        }
        self.capture_previous_focus(window, cx);
        let (default_agent, default_model) = resolve_pr_agent_review_defaults(&self.state);
        self.state
            .gitforge
            .open_agent_review_modal(default_agent, default_model);
        self.gf_agent_review_instructions_input
            .update(cx, |input, cx| {
                input.restore_text(String::new(), cx);
            });
        self.state.open_modal(ActiveModal::GitForgeAgentReview);
        let focus_handle = self
            .gf_agent_review_instructions_input
            .read(cx)
            .focus_handle()
            .clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn submit_gitforge_agent_review(&mut self, cx: &mut Context<Self>) {
        let extra_text = self
            .gf_agent_review_instructions_input
            .read(cx)
            .content()
            .to_string();
        if let Some(modal) = self.state.gitforge.agent_review_modal.as_mut() {
            modal.set_extra_instructions(extra_text);
        } else {
            return;
        }
        let req = match validate_and_build_pr_agent_review_request(&self.state) {
            Ok(req) => req,
            Err(msg) => {
                if let Some(modal) = self.state.gitforge.agent_review_modal.as_mut() {
                    modal.error = Some(msg);
                }
                cx.notify();
                return;
            }
        };
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(server) = self.server_handle.clone() else {
            if let Some(modal) = self.state.gitforge.agent_review_modal.as_mut() {
                modal.error = Some("Embedded server is not ready.".to_string());
            }
            cx.notify();
            return;
        };
        if let Some(modal) = self.state.gitforge.agent_review_modal.as_mut() {
            modal.busy = true;
            modal.error = None;
        }
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { server.start_pr_agent_review(&repo_id_bg, number, req) })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(draft) => {
                        if view.state.gitforge.selected_pr.as_ref() == Some(&(repo_id, number)) {
                            view.state.gitforge.review_draft = Some(draft);
                        }
                        view.state.gitforge.close_agent_review_modal();
                        if view.state.active_modal == ActiveModal::GitForgeAgentReview {
                            view.close_active_modal_without_focus(cx);
                        }
                        view.state.gitforge.notice =
                            Some("Started read-only agent code review.".to_string());
                    }
                    Err(err) => {
                        if let Some(modal) = view.state.gitforge.agent_review_modal.as_mut() {
                            modal.busy = false;
                            modal.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_submit_review_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.gitforge.selected_pr.is_none() {
            return;
        }
        self.capture_previous_focus(window, cx);
        self.state.gitforge.open_submit_review_modal();
        let initial_body = self
            .state
            .gitforge
            .submit_review_modal
            .as_ref()
            .map(|m| m.overall_body_draft.clone())
            .unwrap_or_default();
        self.gf_review_summary_input.update(cx, |input, cx| {
            input.restore_text(initial_body, cx);
        });
        self.state.open_modal(ActiveModal::GitForgeSubmitReview);
        let focus_handle = self.gf_review_summary_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn confirm_gitforge_submit_review(&mut self, cx: &mut Context<Self>) {
        let summary_text = self.gf_review_summary_input.read(cx).content().to_string();
        if let Some(modal) = self.state.gitforge.submit_review_modal.as_mut() {
            modal.set_overall_body(summary_text);
        } else {
            return;
        }
        let input = match build_gitforge_review_submission_input(&self.state.gitforge) {
            Ok(input) => input,
            Err(msg) => {
                if let Some(modal) = self.state.gitforge.submit_review_modal.as_mut() {
                    modal.error = Some(msg.to_string());
                }
                cx.notify();
                return;
            }
        };
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            if let Some(modal) = self.state.gitforge.submit_review_modal.as_mut() {
                modal.error = Some("Embedded server is not ready.".to_string());
            }
            cx.notify();
            return;
        };
        let verdict = self
            .state
            .gitforge
            .submit_review_modal
            .as_ref()
            .map(|m| m.verdict)
            .unwrap_or_default();
        let provider = self
            .state
            .gitforge
            .detail
            .as_ref()
            .map(|d| d.summary.provider)
            .unwrap_or(GitProvider::Github);
        if let Some(modal) = self.state.gitforge.submit_review_modal.as_mut() {
            modal.busy = true;
            modal.error = None;
        }
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.review_pr(&repo_id_bg, number, &input) })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(result) => {
                        view.state.gitforge.close_submit_review_modal();
                        if view.state.active_modal == ActiveModal::GitForgeSubmitReview {
                            view.close_active_modal_without_focus(cx);
                        }
                        let (notice, warning) =
                            format_review_submit_outcome(verdict, provider, number, &result);
                        view.state.gitforge.notice = notice;
                        view.state.gitforge.review_warning = warning;
                        if verdict == PRReviewVerdict::Approve && result.ok {
                            view.state
                                .gitforge
                                .approved_local
                                .insert((repo_id.clone(), number));
                        }
                        if view.state.gitforge.selected_pr.as_ref()
                            == Some(&(repo_id.clone(), number))
                        {
                            view.load_gitforge_pr_detail(repo_id, number, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(modal) = view.state.gitforge.submit_review_modal.as_mut() {
                            modal.busy = false;
                            modal.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_gitforge_diff_file(&mut self, path: String, cx: &mut Context<Self>) {
        if self.state.gitforge.expanded_file.as_deref() == Some(path.as_str()) {
            self.state.gitforge.expanded_file = None;
            cx.notify();
            return;
        }
        self.state.gitforge.expanded_file = Some(path.clone());
        if self.state.gitforge.file_diffs.contains_key(&path) {
            cx.notify();
            return;
        }
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.file_loading = Some(path.clone());
        cx.notify();

        let path_clone = path.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.get_pr_file_diff(&repo_id, number, &path_clone) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.file_loading = None;
                match res {
                    Ok(diff) => {
                        view.state.gitforge.file_diffs.insert(path, diff);
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn approve_gitforge_pr(
        &mut self,
        repo_id: String,
        number: i64,
        provider: GitProvider,
        cx: &mut Context<Self>,
    ) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.action_busy = true;
        self.state.gitforge.notice = None;
        cx.notify();

        let rid = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.review_pr(
                        &rid,
                        number,
                        &PRReviewInput {
                            action: "approve".to_string(),
                            body: String::new(),
                            ..Default::default()
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.action_busy = false;
                match res {
                    Ok(_) => {
                        view.state
                            .gitforge
                            .approved_local
                            .insert((repo_id.clone(), number));
                        view.state.gitforge.notice =
                            Some(format!("Approved {}{number}.", pr_number_prefix(provider)));
                        if view.state.gitforge.selected_pr.as_ref()
                            == Some(&(repo_id.clone(), number))
                        {
                            view.load_gitforge_pr_detail(repo_id, number, cx);
                        }
                    }
                    Err(err) => {
                        view.state.gitforge.list_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn submit_gitforge_comment_or_review(&mut self, cx: &mut Context<Self>) {
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let body = self.state.gitforge.comment_draft.trim().to_string();
        if body.is_empty() {
            return;
        }
        let mode = self.state.gitforge.review_mode;
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };

        self.state.gitforge.action_busy = true;
        self.state.gitforge.detail_error = None;
        cx.notify();

        let rid = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match mode {
                        GitForgeReviewMode::Comment => mgr.comment_pr(&rid, number, &body),
                        GitForgeReviewMode::RequestChanges => mgr
                            .review_pr(
                                &rid,
                                number,
                                &PRReviewInput {
                                    action: "request_changes".to_string(),
                                    body,
                                    ..Default::default()
                                },
                            )
                            .map(|_| ()),
                    }
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.action_busy = false;
                match res {
                    Ok(()) => {
                        view.state.gitforge.comment_draft.clear();
                        view.state.gitforge.review_mode = GitForgeReviewMode::Comment;
                        view.gf_comment_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.gitforge.notice = Some(match mode {
                            GitForgeReviewMode::Comment => "Comment posted.".to_string(),
                            GitForgeReviewMode::RequestChanges => {
                                "Changes request submitted.".to_string()
                            }
                        });
                        view.load_gitforge_pr_detail(repo_id, number, cx);
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_merge_modal(
        &mut self,
        pr: PullRequestSummary,
        allowed_methods: Option<Vec<String>>,
        can_delete_branch: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state
            .gitforge
            .open_merge_dialog(pr, allowed_methods, can_delete_branch);
        self.gf_merge_message_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.state.open_modal(ActiveModal::GitForgeMergeConfirm);
        let focus_handle = self.gf_merge_message_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();
    }

    pub(crate) fn confirm_gitforge_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.state.gitforge.merge_dialog.as_mut() else {
            return;
        };
        if dialog.busy {
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            dialog.error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };
        dialog.busy = true;
        dialog.error = None;
        let repo_id = dialog.pr.watched_repo_id.clone();
        let number = dialog.pr.number;
        let provider = dialog.pr.provider;
        let input = PRMergeInput {
            method: dialog.selected_method.clone(),
            delete_branch: dialog.can_delete_branch && dialog.delete_branch,
            commit_message: dialog.commit_message_draft.trim().to_string(),
            head_sha: dialog.pr.head_sha.clone(),
        };
        cx.notify();

        let _ = window;
        cx.spawn(async move |this, cx| {
            let rid = repo_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move { mgr.merge_pr(&rid, number, &input) })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(merged) => {
                        view.state.gitforge.merge_dialog = None;
                        view.state.active_modal = ActiveModal::None;
                        view.state.gitforge.notice = Some(if merged.warning.is_empty() {
                            format!("Merged {}{number}.", pr_number_prefix(provider))
                        } else {
                            format!(
                                "Merged {}{number} ({}).",
                                pr_number_prefix(provider),
                                merged.warning
                            )
                        });
                        view.load_gitforge_prs(true, cx);
                        if view.state.gitforge.selected_pr.as_ref()
                            == Some(&(repo_id.clone(), number))
                        {
                            view.load_gitforge_pr_detail(repo_id, number, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(d) = view.state.gitforge.merge_dialog.as_mut() {
                            d.busy = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_cherry_pick_modal(
        &mut self,
        pr: PullRequestSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        let repo_id = pr.watched_repo_id.clone();
        self.state.gitforge.open_cherry_pick_dialog(pr);
        self.gf_branch_search_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.state.open_modal(ActiveModal::GitForgeCherryPick);
        let focus_handle = self.gf_branch_search_input.read(cx).focus_handle().clone();
        window.focus(&focus_handle);
        cx.notify();

        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            if let Some(d) = self.state.gitforge.cherry_pick_dialog.as_mut() {
                d.branches_loading = false;
                d.error = Some("Embedded server is not ready.".to_string());
            }
            cx.notify();
            return;
        };

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.list_repo_branches(&repo_id, "") })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(branches) => view.state.gitforge.set_cherry_pick_branches(branches),
                    Err(err) => {
                        if let Some(d) = view.state.gitforge.cherry_pick_dialog.as_mut() {
                            d.branches_loading = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn confirm_gitforge_cherry_pick(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.state.gitforge.cherry_pick_dialog.as_mut() else {
            return;
        };
        if dialog.busy || dialog.selected_branch.trim().is_empty() {
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            dialog.error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };
        dialog.busy = true;
        dialog.error = None;
        let repo_id = dialog.pr.watched_repo_id.clone();
        let number = dialog.pr.number;
        let input = PRCherryPickInput {
            target_branch: dialog.selected_branch.clone(),
            create_merge_request: dialog.create_merge_request,
            message: String::new(),
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let rid = repo_id.clone();
            let res = cx
                .background_executor()
                .spawn(async move { mgr.cherry_pick_pr(&rid, number, &input) })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(cp) => {
                        view.state.gitforge.cherry_pick_dialog = None;
                        view.state.active_modal = ActiveModal::None;
                        view.state.gitforge.notice = Some(if cp.merge_request_number > 0 {
                            format!(
                                "Created cherry-pick MR !{} targeting {}.",
                                cp.merge_request_number, cp.target_branch
                            )
                        } else {
                            format!("Cherry-picked into {}.", cp.target_branch)
                        });
                        view.load_gitforge_prs(true, cx);
                        if view.state.gitforge.selected_pr.as_ref()
                            == Some(&(repo_id.clone(), number))
                        {
                            view.load_gitforge_pr_detail(repo_id, number, cx);
                        }
                    }
                    Err(err) => {
                        if let Some(d) = view.state.gitforge.cherry_pick_dialog.as_mut() {
                            d.busy = false;
                            d.error = Some(err.to_string());
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_gitforge_accounts_modal(
        &mut self,
        tab: GitForgeAccountsTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        self.state.gitforge.reset_accounts_modal(tab);
        self.gf_account_label_input.update(cx, |input, cx| {
            input.restore_text(self.state.gitforge.new_account_label_draft.clone(), cx);
        });
        self.gf_account_base_url_input.update(cx, |input, cx| {
            input.restore_text(self.state.gitforge.new_account_base_url_draft.clone(), cx);
        });
        self.gf_account_token_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        self.gf_remote_query_input.update(cx, |input, cx| {
            input.restore_text(self.state.gitforge.remote_repo_query_draft.clone(), cx);
        });
        self.sync_gitforge_snapshot(cx);
        self.state.open_modal(ActiveModal::GitForgeAccounts);
        cx.notify();
    }

    pub(crate) fn submit_add_gitforge_account(&mut self, cx: &mut Context<Self>) {
        if let Some(editing_id) = self.state.gitforge.editing_account_id.clone() {
            let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
                self.state.gitforge.modal_error = Some("Embedded server is not ready.".to_string());
                cx.notify();
                return;
            };
            let label = self
                .state
                .gitforge
                .new_account_label_draft
                .trim()
                .to_string();
            let token = self
                .state
                .gitforge
                .new_account_token_draft
                .trim()
                .to_string();
            self.clear_gitforge_sensitive_inputs(cx);
            self.state.gitforge.modal_busy = true;
            self.state.gitforge.modal_error = None;
            self.state.gitforge.modal_notice = None;
            cx.notify();

            let secret = token.clone();
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let label_opt = (!label.is_empty()).then_some(label.as_str());
                        let token_opt = (!token.is_empty()).then_some(token.as_str());
                        let updated = mgr
                            .update_account(&editing_id, label_opt, token_opt)
                            .map_err(|e| redact_token(&e.to_string(), &secret));
                        let snap = mgr.state_snapshot();
                        (updated, snap)
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.state.gitforge.modal_busy = false;
                    view.state.gitforge.apply_snapshot(res.1);
                    match res.0 {
                        Ok(acc) => {
                            view.state.gitforge.editing_account_id = None;
                            view.state.gitforge.new_account_label_draft.clear();
                            view.gf_account_label_input.update(cx, |input, cx| {
                                input.restore_text(String::new(), cx);
                            });
                            view.state.gitforge.modal_notice = Some(format!(
                                "Updated {} (@{}).",
                                acc.provider.display_name(),
                                acc.username
                            ));
                        }
                        Err(err) => view.state.gitforge.modal_error = Some(err),
                    }
                    cx.notify();
                });
            })
            .detach();
            return;
        }

        let token = self
            .state
            .gitforge
            .new_account_token_draft
            .trim()
            .to_string();
        if token.is_empty() {
            self.state.gitforge.modal_error =
                Some("Please enter a Personal Access Token (PAT).".to_string());
            cx.notify();
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.modal_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };

        let provider = self.state.gitforge.new_account_provider;
        let label = self
            .state
            .gitforge
            .new_account_label_draft
            .trim()
            .to_string();
        let base_url = self
            .state
            .gitforge
            .new_account_base_url_draft
            .trim()
            .to_string();

        // Clear sensitive PAT draft immediately before async call.
        self.clear_gitforge_sensitive_inputs(cx);
        self.state.gitforge.modal_busy = true;
        self.state.gitforge.modal_error = None;
        self.state.gitforge.modal_notice = None;
        cx.notify();

        let secret = token.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let added = mgr
                        .add_account(provider, &label, &base_url, &token)
                        .map_err(|e| redact_token(&e.to_string(), &secret));
                    let snap = mgr.state_snapshot();
                    (added, snap)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.modal_busy = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(acc) => {
                        view.state.gitforge.new_account_label_draft.clear();
                        view.state.gitforge.new_account_base_url_draft.clear();
                        view.gf_account_label_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.gf_account_base_url_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.remote_access.show_add_git_account = false;
                        view.state.gitforge.modal_notice = Some(format!(
                            "Connected {} (@{}).",
                            acc.provider.display_name(),
                            acc.username
                        ));
                    }
                    Err(err) => {
                        view.state.gitforge.modal_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn start_edit_gitforge_account(
        &mut self,
        acc: GitAccountPublic,
        cx: &mut Context<Self>,
    ) {
        self.clear_gitforge_sensitive_inputs(cx);
        self.state.gitforge.editing_account_id = Some(acc.id);
        self.state.gitforge.new_account_provider = acc.provider;
        self.state.gitforge.new_account_label_draft = acc.label.clone();
        self.gf_account_label_input.update(cx, |input, cx| {
            input.restore_text(acc.label, cx);
        });
        self.state.gitforge.modal_error = None;
        self.state.gitforge.modal_notice = None;
        cx.notify();
    }

    pub(crate) fn cancel_edit_gitforge_account(&mut self, cx: &mut Context<Self>) {
        self.state.gitforge.editing_account_id = None;
        self.state.gitforge.new_account_label_draft.clear();
        self.clear_gitforge_sensitive_inputs(cx);
        self.gf_account_label_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        cx.notify();
    }

    pub(crate) fn reverify_gitforge_account(&mut self, account_id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.modal_busy = true;
        self.state.gitforge.modal_error = None;
        self.state.gitforge.modal_notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let verified = mgr.update_account(&account_id, None, None);
                    let snap = mgr.state_snapshot();
                    (verified, snap)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.modal_busy = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(acc) => {
                        view.state.gitforge.modal_notice = Some(format!(
                            "Connection verified: {} (@{}).",
                            acc.provider.display_name(),
                            acc.username
                        ));
                    }
                    Err(err) => {
                        view.state.gitforge.modal_error =
                            Some(format!("Connection check failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn import_cli_token_for_gitforge(&mut self, cx: &mut Context<Self>) {
        let provider = self.state.gitforge.new_account_provider;
        let base_url = self.state.gitforge.new_account_base_url_draft.clone();
        let (bin, args) = parse_cli_token_args(provider, &base_url);
        self.state.gitforge.cli_token_loading = true;
        self.state.gitforge.modal_error = None;
        self.state.gitforge.modal_notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let output = Command::new(bin)
                        .args(&args)
                        .stdin(Stdio::null())
                        .output()
                        .map_err(|_| {
                            format!(
                                "'{bin}' CLI is not installed on this machine. Please paste a PAT manually."
                            )
                        })?;
                    if !output.status.success() {
                        return Err(format!(
                            "Could not read token from '{bin} auth token'. Sign in to the CLI first or paste a PAT manually."
                        ));
                    }
                    let tok = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if tok.is_empty() {
                        return Err(format!("'{bin}' returned an empty token."));
                    }
                    Ok(tok)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.cli_token_loading = false;
                match res {
                    Ok(tok) => {
                        view.state.gitforge.new_account_token_draft = tok.clone();
                        view.gf_account_token_input.update(cx, |input, cx| {
                            input.restore_text(tok, cx);
                        });
                        view.state.gitforge.modal_notice = Some(format!(
                            "Loaded token from '{bin}' CLI. Click \"Connect account\" to save."
                        ));
                    }
                    Err(err) => {
                        view.state.gitforge.modal_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_gitforge_namespaces(&mut self, cx: &mut Context<Self>) {
        let Some(account_id) = self.state.gitforge.picker_account_id.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.namespaces_loading = true;
        self.state.gitforge.modal_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.list_account_namespaces(&account_id) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.namespaces_loading = false;
                match res {
                    Ok(list) => view.state.gitforge.namespaces = list,
                    Err(err) => view.state.gitforge.modal_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn submit_create_remote_repo(&mut self, cx: &mut Context<Self>) {
        let Some(account_id) = self.state.gitforge.picker_account_id.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        let input = CreateRemoteRepoInput {
            name: self.state.gitforge.create_repo_name_draft.clone(),
            description: self.state.gitforge.create_repo_desc_draft.clone(),
            private: self.state.gitforge.create_repo_private,
            namespace: self.state.gitforge.create_repo_namespace.clone(),
            auto_init: self.state.gitforge.create_repo_auto_init,
            watch: self.state.gitforge.create_repo_watch,
        };
        if input.name.trim().is_empty() {
            self.state.gitforge.modal_error = Some("Please enter a repository name.".to_string());
            cx.notify();
            return;
        }
        self.state.gitforge.modal_busy = true;
        self.state.gitforge.modal_error = None;
        self.state.gitforge.modal_notice = None;
        self.state.gitforge.last_created_repo_url = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let created = mgr.create_remote_repo(&account_id, &input);
                    let snap = mgr.state_snapshot();
                    (created, snap)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.modal_busy = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(repo) => {
                        view.state.gitforge.reset_create_repo_form();
                        view.gf_create_repo_name_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.gf_create_repo_desc_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.gitforge.last_created_repo_url =
                            (!repo.web_url.is_empty()).then_some(repo.web_url.clone());
                        let watch_note = if repo.watched_repo.is_some() {
                            " and automatically watched for PRs/MRs"
                        } else {
                            ""
                        };
                        view.state.gitforge.modal_notice =
                            Some(format!("Created repo {}{watch_note}.", repo.full_name));
                        view.load_gitforge_prs(false, cx);
                    }
                    Err(err) => view.state.gitforge.modal_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn delete_gitforge_account(&mut self, account_id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.modal_busy = true;
        self.state.gitforge.modal_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let del = mgr.delete_account(&account_id);
                    let snap = mgr.state_snapshot();
                    (del, snap)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.modal_busy = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(()) => {
                        view.state.gitforge.modal_notice =
                            Some("Removed Git account and its watched repositories.".to_string());
                    }
                    Err(err) => {
                        view.state.gitforge.modal_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn load_gitforge_remote_repos(&mut self, cx: &mut Context<Self>) {
        let Some(account_id) = self.state.gitforge.picker_account_id.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        let query = self
            .state
            .gitforge
            .remote_repo_query_draft
            .trim()
            .to_string();
        self.state.gitforge.remote_repos_loading = true;
        self.state.gitforge.modal_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.list_remote_repos(&account_id, &query) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.remote_repos_loading = false;
                match res {
                    Ok(repos) => view.state.gitforge.remote_repos = repos,
                    Err(err) => view.state.gitforge.modal_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn watch_gitforge_repo(&mut self, full_name: String, cx: &mut Context<Self>) {
        let Some(account_id) = self.state.gitforge.picker_account_id.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        self.state.gitforge.modal_busy = true;
        self.state.gitforge.modal_error = None;
        cx.notify();

        let name_for_ui = full_name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let added = mgr.add_watched_repo(&account_id, &full_name, true);
                    let snap = mgr.state_snapshot();
                    (added, snap)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.modal_busy = false;
                view.state.gitforge.apply_snapshot(res.1);
                match res.0 {
                    Ok(_) => {
                        for cand in &mut view.state.gitforge.remote_repos {
                            if cand.full_name.eq_ignore_ascii_case(&name_for_ui) {
                                cand.already_watched = true;
                            }
                        }
                        view.state.gitforge.modal_notice =
                            Some(format!("Now watching {name_for_ui}."));
                        view.load_gitforge_prs(false, cx);
                    }
                    Err(err) => view.state.gitforge.modal_error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_gitforge_repo_notify(
        &mut self,
        repo_id: String,
        next_notify: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move {
                    let _ = mgr.update_watched_repo(&repo_id, next_notify);
                    mgr.state_snapshot()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.apply_snapshot(snap);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn remove_gitforge_watched_repo(&mut self, repo_id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move {
                    let _ = mgr.delete_watched_repo(&repo_id);
                    mgr.state_snapshot()
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.apply_snapshot(snap);
                view.load_gitforge_prs(false, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Renders the PR / MR content pane (empty setup prompt or 2-column list + detail view)
    /// without Column 1 sidebar, for embedding inside the unified Git tab shell.
    pub(crate) fn render_pull_requests_content(
        &self,
        inbox_w: f32,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;

        let root = div()
            .flex_1()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .w_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_col();

        if gf.accounts.is_empty() || gf.watched_repos.is_empty() {
            let msg = if gf.accounts.is_empty() {
                "No GitHub or GitLab accounts connected yet. Configure an account to get started."
            } else {
                "No repositories watched yet. Add a repository to view its PR / MR list."
            };
            let mut empty = div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.0))
                .p(px(24.0));
            if let Some(notice) = &gf.notice {
                empty = empty.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(crate::theme::status_tint_for_hex(0x22c55e, 0.133, p))
                        .border_1()
                        .border_color(p.status_positive_border)
                        .text_size(px(12.0))
                        .text_color(crate::theme::status_ink_for_hex(0x86efac, p))
                        .child(notice.clone()),
                );
            }
            if let Some(err) = &gf.list_error {
                empty = empty.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                        .border_1()
                        .border_color(p.status_negative_border)
                        .text_size(px(12.0))
                        .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                        .child(err.clone()),
                );
            }
            return root.child(
                empty
                    .child(icon(IconName::GitPullRequest, p.text_muted, px(28.0)))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(p.text_muted)
                            .child(msg),
                    )
                    .child(
                        div()
                            .id("gf-empty-setup-btn")
                            .px(px(14.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .hover(|s| s.bg(p.btn_primary_hover))
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.btn_primary_ink)
                            .cursor_pointer()
                            .child("Configure Accounts & Repos")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                let tab = if this.state.gitforge.accounts.is_empty() {
                                    GitForgeAccountsTab::Accounts
                                } else {
                                    GitForgeAccountsTab::Repos
                                };
                                this.open_gitforge_accounts_modal(tab, window, cx);
                            })),
                    ),
            );
        }

        let columns = div()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .flex()
            .flex_row()
            .child(self.render_gitforge_list_pane(inbox_w, surfaces, cx))
            .child(
                ui_kit::column_resize_handle(
                    "column-resize-inbox",
                    self.column_drag
                        .is_some_and(|drag| drag.column == ResizeColumn::Inbox),
                    p,
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                        this.on_column_resize_down(ResizeColumn::Inbox, event, cx);
                    }),
                ),
            )
            .child(self.render_gitforge_detail_pane(surfaces, cx));

        root.child(columns)
    }

    /// Renders the 3-column PR / MR workspace matching the Conversation shell
    /// (no top sub-header bar; resizable Columns 1 & 2 with Conversation headers).
    #[allow(dead_code)]
    pub(crate) fn render_pull_requests_view(
        &self,
        sidebar_w: f32,
        inbox_w: f32,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(surfaces.col3_bg)
            .flex()
            .flex_row();

        if !gf.sidebar_collapsed && !gf.accounts.is_empty() && !gf.watched_repos.is_empty() {
            root = root
                .child(self.render_gitforge_sidebar_pane(sidebar_w, cx))
                .child(
                    ui_kit::column_resize_handle(
                        "column-resize-sidebar",
                        self.column_drag
                            .is_some_and(|drag| drag.column == ResizeColumn::Sidebar),
                        p,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, _window, cx| {
                            this.on_column_resize_down(ResizeColumn::Sidebar, event, cx);
                        }),
                    ),
                );
        }

        root.child(self.render_pull_requests_content(inbox_w, surfaces, cx))
    }

    pub(crate) fn render_gitforge_sidebar_pane(
        &self,
        sidebar_w: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let all_selected = gf.repo_filter_id.is_none();

        let add_repo_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "gf-sidebar-repos-add",
                IconName::Plus,
                px(22.0),
                px(13.0),
                false,
                p,
            ),
            "Add or manage watched repos",
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            cx.stop_propagation();
            this.open_gitforge_accounts_modal(GitForgeAccountsTab::Repos, window, cx);
        }));

        let repo_count_meta = Some(SharedString::from(gf.watched_repos.len().to_string()));
        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(2.0))
            .child(
                ui_kit::sidebar_row(
                    "gf-sidebar-repo-all",
                    Some(ui_kit::SidebarRowLeading::Icon {
                        name: IconName::GitPullRequest,
                        accent: None,
                    }),
                    "All repos",
                    Some(gf.open_pr_count),
                    all_selected,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.state.gitforge.repo_filter_id = None;
                    this.load_gitforge_prs(false, cx);
                })),
            )
            .child(ui_kit::section_header(
                "gf-sidebar-section-repos",
                "Repositories",
                false,
                repo_count_meta,
                Some(add_repo_btn.into_any_element()),
                p,
            ));

        for repo in &gf.watched_repos {
            let rid = repo.id.clone();
            let active = gf.repo_filter_id.as_deref() == Some(repo.id.as_str());
            let short_name = short_repo_name(&repo.full_name).to_string();

            // Match local project name (case-insensitive) to reuse the exact project icon & color.
            let matched_project = self
                .state
                .snapshot
                .projects
                .iter()
                .find(|proj| proj.name.trim().eq_ignore_ascii_case(&short_name))
                .map(|proj| proj.name.as_str());

            let (icon_name, accent) = if let Some(proj_name) = matched_project {
                let icon = crate::sidebar_view::project_icon_name(
                    &self.state.project_appearance,
                    proj_name,
                );
                let color = crate::sidebar_view::project_color_name(
                    &self.state.project_appearance,
                    proj_name,
                )
                .map(|c| crate::theme::label_color_tokens(c, self.state.theme.mode).dot);
                (icon, color)
            } else {
                let prov_color = if repo.provider == GitProvider::Gitlab {
                    rgb(0xf97316)
                } else {
                    rgb(0x60a5fa)
                };
                (IconName::GitPullRequest, Some(prov_color))
            };

            let row = ui_kit::sidebar_row(
                SharedString::from(format!("gf-sidebar-repo-{}", repo.id)),
                Some(ui_kit::SidebarRowLeading::Icon {
                    name: icon_name,
                    accent,
                }),
                short_name,
                (repo.open_pr_count > 0).then_some(repo.open_pr_count),
                active,
                None,
                p,
            )
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.state.gitforge.repo_filter_id = Some(rid.clone());
                this.load_gitforge_prs(false, cx);
            }));

            content = content.child(row);
        }

        div()
            .w(px(sidebar_w))
            .h_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .text_color(p.text_primary)
            .child(
                div()
                    .id("gf-repo-sidebar-scroll")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .px(px(10.0))
                    .pt(px(8.0))
                    .pb(px(6.0))
                    .child(content),
            )
    }

    fn render_gitforge_list_pane(
        &self,
        inbox_w: f32,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;

        let active_repo = gf
            .repo_filter_id
            .as_deref()
            .and_then(|rid| gf.watched_repos.iter().find(|r| r.id == rid));
        let header_title = active_repo
            .map(|r| short_repo_name(&r.full_name).to_string())
            .unwrap_or_else(|| "All repos".to_string());

        let refresh_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "gf-refresh-btn",
                IconName::RefreshCw,
                px(28.0),
                px(14.5),
                gf.list_loading,
                p,
            ),
            if gf.list_loading {
                "Loading PR / MR..."
            } else {
                "Refresh PR / MR"
            },
            p,
        )
        .on_click(cx.listener(|this, _e, _w, cx| {
            this.load_gitforge_prs(true, cx);
        }));

        let accounts_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "gf-accounts-btn",
                IconName::Settings,
                px(28.0),
                px(14.5),
                false,
                p,
            ),
            "Accounts & Repos",
            p,
        )
        .on_click(cx.listener(|this, _e, window, cx| {
            this.open_gitforge_accounts_modal(GitForgeAccountsTab::Accounts, window, cx);
        }));

        let column_header = div()
            .h(px(50.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(surfaces.col2_border)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(IconName::GitPullRequest, p.text_muted, px(14.0)).flex_shrink_0())
                    .child(
                        div()
                            .min_w(px(0.0))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(header_title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .flex_shrink_0()
                    .child(refresh_btn)
                    .child(accounts_btn),
            );

        let mut state_segmented = div()
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .p(px(2.0))
            .rounded(px(7.0))
            .bg(p.bg_raised)
            .gap(px(2.0));

        for tab in [
            GitForgePrStateFilter::Open,
            GitForgePrStateFilter::Merged,
            GitForgePrStateFilter::All,
        ] {
            let active = gf.state_filter == tab;
            state_segmented = state_segmented.child(
                div()
                    .id(SharedString::from(format!("gf-tab-{}", tab.as_api_str())))
                    .flex_1()
                    .min_w(px(0.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if active {
                        p.bg_session_detail
                    } else {
                        rgb_alpha(0, 0)
                    })
                    .hover(|s| if active { s } else { s.bg(p.bg_hover) })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.5))
                    .font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active { p.text_primary } else { p.text_muted })
                    .cursor_pointer()
                    .child(tab.label())
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if this.state.gitforge.state_filter != tab {
                            this.state.gitforge.state_filter = tab;
                            this.load_gitforge_prs(true, cx);
                        }
                    })),
            );
        }

        let filter_bar = div()
            .w_full()
            .px(px(12.0))
            .py(px(8.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_b_1()
            .border_color(surfaces.col2_border)
            .child(state_segmented);

        let mut list_scroll = div()
            .id("gf-pr-list-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .flex()
            .flex_col();

        if gf.prs.is_empty() {
            list_scroll = list_scroll.child(
                div()
                    .m(px(12.0))
                    .p(px(16.0))
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(if gf.list_loading {
                        "Loading PR / MR list..."
                    } else {
                        "No PR / MR matches the current filter."
                    }),
            );
        } else {
            for pr in &gf.prs {
                list_scroll = list_scroll.child(self.render_gitforge_pr_card(pr, cx));
            }
        }

        div()
            .w(px(inbox_w))
            .flex_shrink_0()
            .h_full()
            .bg(surfaces.col2_bg)
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .child(column_header)
            .child(filter_bar)
            .child(list_scroll)
    }

    /// Renders a single PR / MR item matching Column 2 session cards (`render_session_card_v2`).
    fn render_gitforge_pr_card(&self, pr: &PullRequestSummary, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let selected = self.state.gitforge.selected_pr.as_ref()
            == Some(&(pr.watched_repo_id.clone(), pr.number));
        let (st_color, st_label) = state_badge_color(&pr.state, pr.draft);
        let (ci_color, ci_label) = ci_badge_color(&pr.ci_status);
        let prefix = pr_number_prefix(pr.provider);
        let short_repo = short_repo_name(&pr.repo_full_name).to_string();

        let rid = pr.watched_repo_id.clone();
        let num = pr.number;

        let ci_lower = pr.ci_status.to_ascii_lowercase();
        let accent_bar_color = if selected {
            Some(p.accent_primary)
        } else if ci_lower == "failed" {
            Some(p.status_negative)
        } else if ci_lower == "pending" {
            Some(p.accent_amber)
        } else if pr.state.eq_ignore_ascii_case("open") && !pr.draft && ci_lower == "success" {
            Some(p.status_positive)
        } else {
            None
        };

        let show_state_pill = pr.is_context_parent
            || pr.draft
            || (self.state.gitforge.state_filter == GitForgePrStateFilter::All)
            || (self.state.gitforge.state_filter == GitForgePrStateFilter::Open
                && !pr.state.eq_ignore_ascii_case("open"));

        let now_ms = current_epoch_ms();
        let rel_time = format_relative_time(pr_display_timestamp(pr), now_ms);

        // Line 1: title (left, truncated) + relative time (right, matching session card slot).
        let mut top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .w_full()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(13.0))
                    .line_height(px(18.0))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(p.text_primary)
                    .child(pr.title.clone()),
            );
        if !rel_time.is_empty() {
            top_row = top_row.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.5))
                    .line_height(px(16.0))
                    .text_color(if selected {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .child(rel_time),
            );
        }

        // Line 2: branch summary line (wrapped in a flex row so GPUI doesn't cache a 0px ellipsis truncation).
        let has_branches =
            !pr.source_branch.trim().is_empty() || !pr.target_branch.trim().is_empty();
        let branch_line = has_branches.then(|| {
            div()
                .flex()
                .items_center()
                .w_full()
                .min_w(px(0.0))
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(p.text_muted)
                        .child(format!("{} → {}", pr.source_branch, pr.target_branch)),
                )
        });

        // Line 3: meta row (repo chip + author on left, status/CI indicator on right).
        let prov_tint = if pr.provider == GitProvider::Gitlab {
            rgb(0xf97316)
        } else {
            rgb(0x60a5fa)
        };
        let meta_left = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .flex_shrink_0()
                    .max_w(px(150.0))
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(icon(IconName::GitPullRequest, prov_tint, px(10.5)).flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.0))
                            .text_color(p.text_secondary)
                            .child(format!("{short_repo} {prefix}{num}")),
                    ),
            )
            .child(
                div()
                    .truncate()
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(format!("@{}", pr.author)),
            );

        let mut meta_trailing = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
        if !ci_label.is_empty() {
            meta_trailing = meta_trailing.child(ui_kit::status_dot(rgb(ci_color), px(6.5)));
        }
        if show_state_pill {
            meta_trailing = meta_trailing.child(
                div()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb_alpha(st_color, 0x55))
                    .bg(rgb_alpha(st_color, 0x1a))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(st_color))
                    .child(if pr.is_context_parent {
                        "Origin"
                    } else {
                        st_label
                    }),
            );
        }

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .w_full()
            .child(meta_left)
            .child(meta_trailing);

        let card_bg = if selected { p.bg_card } else { rgb_alpha(0, 0) };
        let hover_bg = if selected {
            p.bg_card
        } else {
            p.bg_session_hover
        };

        let mut wrapper = div().w_full().flex().flex_col();

        let mut card = div()
            .id(SharedString::from(format!("gf-card-{}", pr.id)))
            .relative()
            .overflow_hidden()
            .w_full()
            .px(px(14.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(card_bg)
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.select_gitforge_pr(rid.clone(), num, cx);
            }))
            .child(top_row)
            .when_some(branch_line, |el, line| el.child(line))
            .child(meta_row);

        if let Some(bar_color) = accent_bar_color {
            card = card.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(px(0.0))
                    .w(px(3.0))
                    .bg(bar_color),
            );
        }

        wrapper = wrapper.child(card);

        if !pr.cherry_picks.is_empty() {
            let mut children_box = div()
                .w_full()
                .border_b_1()
                .border_color(p.border_hairline)
                .pl(px(22.0))
                .pr(px(14.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(3.0));
            for child in &pr.cherry_picks {
                let crid = child.watched_repo_id.clone();
                let cnum = child.number;
                let cprefix = pr_number_prefix(child.provider);
                let (cst_col, cst_lbl) = state_badge_color(&child.state, child.draft);
                children_box = children_box.child(
                    div()
                        .id(SharedString::from(format!("gf-child-{}", child.id)))
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(p.bg_session_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.select_gitforge_pr(crid.clone(), cnum, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.text_secondary)
                                .truncate()
                                .child(format!(
                                    "↳ {} · {cprefix}{cnum} {}",
                                    child.target_branch, child.title
                                )),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.0))
                                .text_color(rgb(cst_col))
                                .child(cst_lbl),
                        ),
                );
            }
            wrapper = wrapper.child(children_box);
        }

        wrapper
    }

    fn render_gitforge_detail_pane(
        &self,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let mut pane = div()
            .id("gf-detail-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(surfaces.col3_bg)
            .overflow_y_scroll()
            .flex()
            .flex_col();

        if let Some(notice) = &gf.notice {
            pane = pane.child(
                div()
                    .mx(px(24.0))
                    .mt(px(12.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0x22c55e, 0.133, p))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0x86efac, p))
                    .child(notice.clone()),
            );
        }
        if let Some(err) = &gf.list_error {
            pane = pane.child(
                div()
                    .mx(px(24.0))
                    .mt(px(12.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        if let Some(warning) = &gf.review_warning {
            pane = pane.child(
                div()
                    .mx(px(24.0))
                    .mt(px(12.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.14, p))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.45, p))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .min_w(px(0.0))
                            .child(icon(
                                IconName::AlertTriangle,
                                crate::theme::status_ink_for_hex(0xfbbf24, p),
                                px(14.0),
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(12.0))
                                    .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                                    .child(warning.clone()),
                            ),
                    )
                    .child(
                        ui_kit::icon_button(
                            "gf-review-warning-dismiss",
                            IconName::X,
                            px(22.0),
                            px(12.0),
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.state.gitforge.review_warning = None;
                            cx.notify();
                        })),
                    ),
            );
        }

        if let Some(err) = &gf.detail_error {
            pane = pane.child(
                div()
                    .mx(px(24.0))
                    .mt(px(12.0))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        if let Some(form) = gf.create_pr_form.as_ref() {
            pane = pane.child(self.render_gitforge_create_pr_panel(form, cx));
            if gf.detail.is_none() {
                return pane;
            }
        }

        if gf.detail_loading && gf.detail.is_none() {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child("Loading PR / MR details..."),
            );
        }

        let Some(detail) = gf.detail.as_ref() else {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.0))
                    .p(px(24.0))
                    .child(icon(IconName::GitPullRequest, p.text_muted, px(28.0)))
                    .child(div().text_size(px(13.0)).text_color(p.text_muted).child(
                        "Select a PR / MR on the left to view details, diff, approve, and merge.",
                    )),
            );
        };

        // Flat, unified header + review toolbar + underline tab bar.
        let header_and_tabs = div()
            .px(px(28.0))
            .pt(px(20.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(self.render_gitforge_detail_header(detail, cx))
            .child(self.render_gitforge_review_toolbar(detail, cx))
            .when(gf.is_draft_stale(), |el| {
                el.child(self.render_gitforge_stale_draft_banner(detail, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(20.0))
                    .child(self.render_detail_tab_btn(
                        "gf-dtab-overview",
                        format!("Overview ({})", detail.comments.len()),
                        GitForgeDetailTab::Overview,
                        cx,
                    ))
                    .child(self.render_detail_tab_btn(
                        "gf-dtab-commits",
                        format!("Commits ({})", detail.commits.len()),
                        GitForgeDetailTab::Commits,
                        cx,
                    ))
                    .child(self.render_detail_tab_btn(
                        "gf-dtab-files",
                        format!(
                            "Diff ({} · +{} / -{})",
                            detail.files.len(),
                            detail.total_additions,
                            detail.total_deletions
                        ),
                        GitForgeDetailTab::Files,
                        cx,
                    )),
            );

        pane = pane.child(header_and_tabs);

        let mut content = div()
            .px(px(28.0))
            .py(px(20.0))
            .flex()
            .flex_col()
            .gap(px(16.0));

        if detail.parent_pr.is_some()
            || !detail.summary.cherry_picks.is_empty()
            || !detail.sibling_cherry_picks.is_empty()
        {
            content = content.child(self.render_gitforge_lineage_card(detail, cx));
        }

        match gf.detail_tab {
            GitForgeDetailTab::Overview => {
                content = content.child(self.render_gitforge_overview_tab(detail, cx));
            }
            GitForgeDetailTab::Commits => {
                content = content.child(self.render_gitforge_commits_tab(detail));
            }
            GitForgeDetailTab::Files => {
                content = content.child(self.render_gitforge_files_tab(detail, cx));
            }
        }

        pane.child(content)
    }

    fn render_gitforge_review_toolbar(
        &self,
        _detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let (total, included, human_count, agent_count, _) = gf.draft_counts();
        let agent_running = gf.is_agent_review_running();
        let chip_label = format_review_draft_chip(total, included, human_count, agent_count);

        let mut left_group = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if total > 0 {
                        tinted(p.accent_primary, 0.45)
                    } else {
                        p.border_hairline
                    })
                    .bg(if total > 0 {
                        tinted(p.accent_primary, 0.14)
                    } else {
                        p.bg_card
                    })
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if total > 0 {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .child(chip_label),
            );

        if gf.draft_saving {
            left_group = left_group.child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child("Saving..."),
            );
        }

        let mut ask_btn = div()
            .id("gf-ask-agent-review-btn")
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if agent_running {
                p.border_hairline
            } else {
                p.border_strong
            })
            .bg(if agent_running {
                p.bg_card
            } else {
                p.bg_session_detail
            })
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if agent_running {
                p.text_muted
            } else {
                p.text_primary
            })
            .child(icon(
                IconName::Bot,
                if agent_running {
                    p.text_muted
                } else {
                    p.accent_primary
                },
                px(13.0),
            ))
            .child("Ask Agent to Review");
        if !agent_running {
            ask_btn = ask_btn
                .cursor_pointer()
                .hover(|s| s.bg(p.bg_hover))
                .on_click(cx.listener(|this, _e, window, cx| {
                    this.open_gitforge_agent_review_modal(window, cx);
                }));
        }

        let finish_btn = div()
            .id("gf-finish-review-btn")
            .px(px(11.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if included > 0 {
                p.btn_primary_bg
            } else {
                p.border_strong
            })
            .bg(if included > 0 {
                p.btn_primary_bg
            } else {
                p.bg_raised
            })
            .hover(|s| {
                if included > 0 {
                    s.bg(p.btn_primary_hover)
                } else {
                    s.bg(p.bg_hover)
                }
            })
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if included > 0 {
                p.btn_primary_ink
            } else {
                p.text_primary
            })
            .child(icon(
                IconName::CheckCircle,
                if included > 0 {
                    p.btn_primary_ink
                } else {
                    p.text_secondary
                },
                px(13.0),
            ))
            .child(format!("Finish Review ({included})"))
            .on_click(cx.listener(|this, _e, window, cx| {
                this.open_gitforge_submit_review_modal(window, cx);
            }));

        let top_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(left_group)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(ask_btn)
                    .child(finish_btn),
            );

        let mut card = div()
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_row);

        if let Some(run) = gf.review_draft.as_ref().and_then(|d| d.agent_run.as_ref()) {
            let status = build_agent_review_status_view(run);
            let is_worktree = run.context_mode == PRAgentReviewContextMode::Worktree;
            let mut status_left = div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(7.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .w(px(7.0))
                        .h(px(7.0))
                        .rounded_full()
                        .flex_shrink_0()
                        .bg(rgb(status.color_hex)),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .child(status.label),
                )
                .child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(if is_worktree {
                            p.status_positive_border
                        } else {
                            crate::theme::status_tint_for_hex(0xf59e0b, 0.45, p)
                        })
                        .bg(if is_worktree {
                            p.status_positive_surface
                        } else {
                            crate::theme::status_tint_for_hex(0xf59e0b, 0.12, p)
                        })
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(if is_worktree {
                            p.status_positive_ink
                        } else {
                            crate::theme::status_ink_for_hex(0xfbbf24, p)
                        })
                        .child(status.context_badge),
                );
            if let Some(err_text) = status.error_text {
                status_left = status_left.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.status_negative_ink)
                        .child(err_text),
                );
            }

            let mut status_right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
            if let Some(sid) = status.session_id {
                status_right = status_right.child(
                    div()
                        .id("gf-agent-review-open-session-btn")
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .child("Open Session")
                        .on_click(cx.listener(move |this, _e, window, cx| {
                            this.open_gitforge_agent_review_session(sid.clone(), window, cx);
                        })),
                );
            }
            if status.can_cancel {
                let busy = gf.action_busy;
                let mut cancel_btn = div()
                    .id("gf-agent-review-cancel-btn")
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if busy {
                        p.text_muted
                    } else {
                        p.status_negative_ink
                    })
                    .child("Cancel");
                if !busy {
                    cancel_btn = cancel_btn
                        .cursor_pointer()
                        .hover(|s| s.bg(tinted(p.status_negative, 0.24)))
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.cancel_gitforge_agent_review(cx);
                        }));
                }
                status_right = status_right.child(cancel_btn);
            }

            card = card.child(
                div()
                    .pt(px(7.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(status_left)
                    .child(status_right),
            );
        }

        card
    }

    fn render_gitforge_stale_draft_banner(
        &self,
        detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let draft_sha = gf
            .review_draft
            .as_ref()
            .map(|d| short_commit_sha(&d.head_sha))
            .unwrap_or_default();
        let detail_sha = short_commit_sha(&detail.summary.head_sha);
        let saving = gf.draft_saving;

        let mut revalidate_btn = div()
            .id("gf-revalidate-draft-btn")
            .flex_shrink_0()
            .px(px(10.0))
            .py(px(4.5))
            .rounded(px(6.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.5, p))
            .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.2, p))
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
            .child(if saving {
                "Re-validating..."
            } else {
                "Re-validate against new diff"
            });
        if !saving {
            revalidate_btn = revalidate_btn
                .cursor_pointer()
                .hover(|s| s.bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.3, p)))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.revalidate_gitforge_review_draft(cx);
                }));
        }

        div()
            .px(px(12.0))
            .py(px(8.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.45, p))
            .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.14, p))
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(icon(
                        IconName::AlertTriangle,
                        crate::theme::status_ink_for_hex(0xfbbf24, p),
                        px(14.0),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                            .child(format!(
                                "Review draft was created on {draft_sha}, but PR head is now {detail_sha}. Re-validate comments against the new diff."
                            )),
                    ),
            )
            .child(revalidate_btn)
    }

    fn render_detail_tab_btn(
        &self,
        id: &'static str,
        label: String,
        tab: GitForgeDetailTab,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let active = self.state.gitforge.detail_tab == tab;
        div()
            .id(id)
            .pb(px(10.0))
            .border_b_2()
            .border_color(if active {
                p.focus_ring
            } else {
                rgb_alpha(0, 0)
            })
            .text_size(px(12.5))
            .font_weight(if active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(if active { p.text_primary } else { p.text_muted })
            .hover(|s| s.text_color(p.text_primary))
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.state.gitforge.detail_tab = tab;
                cx.notify();
            }))
    }

    fn render_gitforge_create_pr_panel(
        &self,
        form: &crate::gitforge_state::GitForgeCreatePrState,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let selected_repo_name = form
            .repo_id
            .as_deref()
            .and_then(|rid| gf.watched_repos.iter().find(|r| r.id == rid))
            .map(|r| r.full_name.clone())
            .unwrap_or_else(|| "No watched repository matched".to_string());

        let mut repo_pills = div().flex().flex_wrap().gap(px(6.0));
        for repo in &gf.watched_repos {
            let rid = repo.id.clone();
            let active = form.repo_id.as_deref() == Some(repo.id.as_str());
            repo_pills = repo_pills.child(
                div()
                    .id(SharedString::from(format!("gf-create-repo-{}", repo.id)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active { p.bg_hover } else { p.bg_raised })
                    .text_size(px(11.0))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .cursor_pointer()
                    .child(short_repo_name(&repo.full_name).to_string())
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(f) = this.state.gitforge.create_pr_form.as_mut() {
                            f.repo_id = Some(rid.clone());
                            f.error = None;
                        }
                        this.state.gitforge.repo_filter_id = Some(rid.clone());
                        cx.notify();
                    })),
            );
        }

        let mut card = div()
            .mx(px(24.0))
            .mt(px(16.0))
            .mb(px(12.0))
            .p(px(16.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(icon(IconName::GitPullRequest, p.accent_primary, px(15.0)))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child("Create PR / MR from Worktree"),
                            ),
                    )
                    .child(
                        ui_kit::icon_button(
                            "gf-create-pr-close",
                            IconName::X,
                            px(24.0),
                            px(13.0),
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.close_gitforge_create_pr_form(cx);
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(format!("Repository: {selected_repo_name}")),
                    )
                    .child(repo_pills),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(icon(IconName::GitBranch, p.text_muted, px(11.0)))
                            .child(div().text_size(px(11.5)).text_color(p.text_primary).child(
                                if form.source_branch.is_empty() {
                                    "unknown branch".to_string()
                                } else {
                                    form.source_branch.clone()
                                },
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .child("→"),
                    )
                    .child(
                        div()
                            .w(px(220.0))
                            .child(self.gf_create_pr_target_input.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child("Title"),
                    )
                    .child(self.gf_create_pr_title_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child("Description"),
                    )
                    .child(self.gf_create_pr_body_input.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .id("gf-create-pr-push-toggle")
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(if form.push_before_create {
                                p.accent_primary
                            } else {
                                p.border_hairline
                            })
                            .bg(if form.push_before_create {
                                p.bg_hover
                            } else {
                                p.bg_raised
                            })
                            .text_size(px(11.0))
                            .text_color(p.text_primary)
                            .cursor_pointer()
                            .child(if form.push_before_create {
                                "Push branch before creating: On"
                            } else {
                                "Push branch before creating: Off"
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                if let Some(f) = this.state.gitforge.create_pr_form.as_mut() {
                                    f.push_before_create = !f.push_before_create;
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("gf-create-pr-draft-toggle")
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(if form.draft {
                                p.accent_primary
                            } else {
                                p.border_hairline
                            })
                            .bg(if form.draft { p.bg_hover } else { p.bg_raised })
                            .text_size(px(11.0))
                            .text_color(p.text_primary)
                            .cursor_pointer()
                            .child(if form.draft {
                                "Draft: Yes"
                            } else {
                                "Draft: No"
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                if let Some(f) = this.state.gitforge.create_pr_form.as_mut() {
                                    f.draft = !f.draft;
                                }
                                cx.notify();
                            })),
                    ),
            );

        if let Some(err) = &form.error {
            card = card.child(
                div()
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .text_size(px(11.5))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        let submit_disabled = form.busy || gf.can_submit_create_pr().is_err();
        card.child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("gf-create-pr-cancel")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(|s| s.bg(p.bg_hover))
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .cursor_pointer()
                        .child("Cancel")
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.close_gitforge_create_pr_form(cx);
                        })),
                )
                .child(
                    div()
                        .id("gf-create-pr-submit")
                        .px(px(14.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(if submit_disabled {
                            p.bg_raised
                        } else {
                            p.btn_primary_bg
                        })
                        .hover(|s| {
                            if submit_disabled {
                                s
                            } else {
                                s.bg(p.btn_primary_hover)
                            }
                        })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if submit_disabled {
                            p.text_muted
                        } else {
                            p.btn_primary_ink
                        })
                        .cursor_pointer()
                        .child(if form.busy {
                            "Creating..."
                        } else {
                            "Create PR / MR"
                        })
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            this.submit_gitforge_create_pr(cx);
                        })),
                ),
        )
    }

    fn render_gitforge_detail_header(
        &self,
        detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let s = &detail.summary;
        let prefix = pr_number_prefix(s.provider);
        let short_repo = short_repo_name(&s.repo_full_name).to_string();
        let (st_col, st_lbl) = state_badge_color(&s.state, s.draft);
        let (ci_col, ci_lbl) = ci_badge_color(&s.ci_status);
        let is_open = s.state.eq_ignore_ascii_case("open");
        let is_merged_gl =
            s.provider == GitProvider::Gitlab && s.state.eq_ignore_ascii_case("merged");

        let mut actions = div().flex().flex_shrink_0().items_center().gap(px(6.0));
        if is_open {
            let rid = s.watched_repo_id.clone();
            let num = s.number;
            let prov = s.provider;
            actions = actions.child(
                div()
                    .id("gf-detail-approve-btn")
                    .px(px(11.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if detail.approved_by_me {
                        p.status_positive_border
                    } else {
                        p.border_strong
                    })
                    .bg(if detail.approved_by_me {
                        p.status_positive_surface
                    } else {
                        p.bg_raised
                    })
                    .hover(|st| st.bg(p.bg_hover))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if detail.approved_by_me {
                        p.status_positive_ink
                    } else {
                        p.text_primary
                    })
                    .cursor_pointer()
                    .child(icon(
                        IconName::Check,
                        if detail.approved_by_me {
                            p.status_positive_ink
                        } else {
                            p.text_secondary
                        },
                        px(13.0),
                    ))
                    .child(if detail.approved_by_me {
                        "Approved"
                    } else {
                        "Approve"
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.approve_gitforge_pr(rid.clone(), num, prov, cx);
                    })),
            );

            let can_merge = can_quick_merge_pr(s).is_ok();
            let summary_clone = s.clone();
            let methods = detail.allowed_merge_methods.clone();
            let can_del = detail.can_delete_source_branch;
            let mut mbtn = div()
                .id("gf-detail-merge-btn")
                .px(px(12.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .bg(if can_merge {
                    p.btn_primary_bg
                } else {
                    p.bg_hover
                })
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if can_merge {
                    p.btn_primary_ink
                } else {
                    p.text_muted
                })
                .child("Merge");
            if can_merge {
                mbtn = mbtn
                    .cursor_pointer()
                    .hover(|st| st.bg(p.btn_primary_hover))
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.open_gitforge_merge_modal(
                            summary_clone.clone(),
                            Some(methods.clone()),
                            Some(can_del),
                            window,
                            cx,
                        );
                    }));
            }
            actions = actions.child(mbtn);
        }
        if is_merged_gl {
            let summary_clone = s.clone();
            actions = actions.child(
                div()
                    .id("gf-detail-cp-btn")
                    .px(px(11.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x7c3aed, 0.45, p))
                    .bg(crate::theme::status_tint_for_hex(0x7c3aed, 0.16, p))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0xc4b5fd, p))
                    .cursor_pointer()
                    .child("Cherry-pick")
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.open_gitforge_cherry_pick_modal(summary_clone.clone(), window, cx);
                    })),
            );
        }
        let ext_link = is_safe_http_url(&s.web_url).then(|| {
            let url = s.web_url.clone();
            div()
                .id("gf-detail-open-ext-btn")
                .flex_shrink_0()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .hover(|st| st.bg(p.bg_hover))
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .cursor_pointer()
                .child(icon(IconName::ExternalLink, p.text_muted, px(13.0)))
                .child(s.provider.display_name())
                .on_click(move |_e, _w, _cx| open_external_url_safe(&url))
        });

        let mut meta_left = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .min_w(px(0.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(format!(
                        "{} · {short_repo} {prefix}{}",
                        s.provider.display_name(),
                        s.number
                    )),
            )
            .child(
                div()
                    .px(px(7.0))
                    .py(px(1.5))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(st_col, 0x22))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(st_col))
                    .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgb(st_col)))
                    .child(st_lbl),
            );

        if !ci_lbl.is_empty() {
            meta_left = meta_left.child(
                div()
                    .px(px(7.0))
                    .py(px(1.5))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(ci_col, 0x22))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(ci_col))
                    .child(ci_lbl),
            );
        }

        if detail.approved_count > 0 || detail.approved_by_me {
            meta_left = meta_left.child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.status_positive_ink)
                    .child(format!(
                        "{} approved{}",
                        detail.approved_count,
                        if detail.approved_by_me {
                            " (including you)"
                        } else {
                            ""
                        }
                    )),
            );
        }

        if !s.mergeable.is_empty() && s.mergeable != "unknown" && s.mergeable != "mergeable" {
            meta_left = meta_left.child(
                div()
                    .text_size(px(11.0))
                    .text_color(if s.mergeable == "conflicting" {
                        p.status_negative_ink
                    } else {
                        p.text_muted
                    })
                    .child(format!("Merge: {}", s.mergeable)),
            );
        }

        let mut top_bar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(meta_left);
        if let Some(link) = ext_link {
            top_bar = top_bar.child(link);
        }

        let title_row = div()
            .flex()
            .items_start()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(px(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(s.title.clone()),
            )
            .child(actions);

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(top_bar)
            .child(title_row)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(icon(IconName::GitBranch, p.text_muted, px(13.0)))
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.bg_raised)
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(s.source_branch.clone()),
                    )
                    .child("→")
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.bg_raised)
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(s.target_branch.clone()),
                    )
                    .child({
                        let now_ms = current_epoch_ms();
                        let rel = format_relative_time(pr_display_timestamp(s), now_ms);
                        if rel.is_empty() {
                            format!("· by @{}", s.author)
                        } else if s.state.eq_ignore_ascii_case("merged") && s.merged_at.is_some() {
                            format!("· by @{} · merged {rel}", s.author)
                        } else {
                            format!("· by @{} · updated {rel}", s.author)
                        }
                    }),
            )
    }

    fn render_gitforge_lineage_card(
        &self,
        detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mut card = div()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child("Cherry-pick lineage"),
            );

        if let Some(parent) = &detail.parent_pr {
            let rid = parent.watched_repo_id.clone();
            let num = parent.number;
            let pfx = pr_number_prefix(parent.provider);
            card = card.child(
                div()
                    .id("gf-lineage-parent")
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "Origin: {pfx}{num} {} ({})",
                        parent.title, parent.state
                    ))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.select_gitforge_pr(rid.clone(), num, cx);
                    })),
            );
        }
        for child in &detail.summary.cherry_picks {
            let rid = child.watched_repo_id.clone();
            let num = child.number;
            let pfx = pr_number_prefix(child.provider);
            card = card.child(
                div()
                    .id(SharedString::from(format!("gf-lineage-child-{}", child.id)))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "↳ {} · {pfx}{num} {} ({})",
                        child.target_branch, child.title, child.state
                    ))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.select_gitforge_pr(rid.clone(), num, cx);
                    })),
            );
        }
        for sib in &detail.sibling_cherry_picks {
            let rid = sib.watched_repo_id.clone();
            let num = sib.number;
            let pfx = pr_number_prefix(sib.provider);
            card = card.child(
                div()
                    .id(SharedString::from(format!("gf-lineage-sib-{}", sib.id)))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "Same origin → {} · {pfx}{num} {} ({})",
                        sib.target_branch, sib.title, sib.state
                    ))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.select_gitforge_pr(rid.clone(), num, cx);
                    })),
            );
        }
        card
    }

    fn render_gitforge_overview_tab(
        &self,
        detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mut box_el = div().flex().flex_col().gap(px(20.0));

        // Description rendered as real Markdown with HTML <br> tags normalized.
        let body_md = normalize_pr_body_markdown(&detail.body);
        if !body_md.is_empty() {
            box_el = box_el.child(
                div()
                    .pb(px(18.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .child(render_markdown_with_ctx(
                        &body_md,
                        &format!("gf-body-{}", detail.summary.number),
                        p,
                        p.text_primary,
                        MarkdownRenderCtx::default(),
                    )),
            );
        }

        if !detail.checks.is_empty() {
            let mut checks_card = div()
                .pb(px(16.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("CI / Pipeline checks"),
                );
            for chk in &detail.checks {
                let (c, _) = ci_badge_color(&chk.status);
                checks_card =
                    checks_card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .text_size(px(12.0))
                            .child(div().w(px(7.0)).h(px(7.0)).rounded_full().bg(rgb(c)))
                            .child(div().text_color(p.text_secondary).child(
                                if chk.stage.is_empty() {
                                    chk.name.clone()
                                } else {
                                    format!("{} / {}", chk.stage, chk.name)
                                },
                            ))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(rgb(c))
                                    .child(chk.status.clone()),
                            ),
                    );
            }
            box_el = box_el.child(checks_card);
        }

        // Comments timeline
        let mut comments_section = div().flex().flex_col().gap(px(10.0)).child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child(icon(IconName::MessageSquare, p.text_muted, px(13.5)))
                .child(format!("Comments & Reviews ({})", detail.comments.len())),
        );
        if detail.comments.is_empty() {
            comments_section = comments_section.child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("No comments yet."),
            );
        } else {
            for (c_ix, c) in detail.comments.iter().enumerate() {
                let comment_md = normalize_pr_body_markdown(&c.body);
                comments_section = comments_section.child(
                    div()
                        .p(px(12.0))
                        .rounded(px(8.0))
                        .bg(p.bg_raised)
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    div()
                                        .w(px(22.0))
                                        .h(px(22.0))
                                        .rounded_full()
                                        .bg(p.bg_hover)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(author_initial(&c.author)),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(format!("@{}", c.author)),
                                )
                                .child(div().text_size(px(11.0)).text_color(p.text_muted).child({
                                    let rel =
                                        format_relative_time(c.created_at, current_epoch_ms());
                                    if rel.is_empty() {
                                        c.kind.clone()
                                    } else {
                                        format!("{} · {rel}", c.kind)
                                    }
                                })),
                        )
                        .child(render_markdown_with_ctx(
                            &comment_md,
                            &format!("gf-comment-{}-{c_ix}", detail.summary.number),
                            p,
                            p.text_secondary,
                            MarkdownRenderCtx::default(),
                        )),
                );
            }
        }
        box_el = box_el.child(comments_section);

        // Clean, calm comment / review composer
        let mode = self.state.gitforge.review_mode;
        let can_send = !self.state.gitforge.action_busy
            && !self.state.gitforge.comment_draft.trim().is_empty();
        let composer = div()
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(self.gf_comment_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .p(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.bg_raised)
                            .gap(px(2.0))
                            .child(
                                div()
                                    .id("gf-mode-comment")
                                    .px(px(9.0))
                                    .py(px(3.5))
                                    .rounded(px(5.0))
                                    .bg(if mode == GitForgeReviewMode::Comment {
                                        p.bg_session_detail
                                    } else {
                                        rgb_alpha(0, 0)
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(if mode == GitForgeReviewMode::Comment {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if mode == GitForgeReviewMode::Comment {
                                        p.text_primary
                                    } else {
                                        p.text_muted
                                    })
                                    .cursor_pointer()
                                    .child("Comment")
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.gitforge.review_mode =
                                            GitForgeReviewMode::Comment;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("gf-mode-req-changes")
                                    .px(px(9.0))
                                    .py(px(3.5))
                                    .rounded(px(5.0))
                                    .bg(if mode == GitForgeReviewMode::RequestChanges {
                                        p.status_negative_surface
                                    } else {
                                        rgb_alpha(0, 0)
                                    })
                                    .text_size(px(11.5))
                                    .font_weight(if mode == GitForgeReviewMode::RequestChanges {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if mode == GitForgeReviewMode::RequestChanges {
                                        p.status_negative_ink
                                    } else {
                                        p.text_muted
                                    })
                                    .cursor_pointer()
                                    .child("Request changes")
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.gitforge.review_mode =
                                            GitForgeReviewMode::RequestChanges;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("gf-send-comment-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(if can_send {
                                if mode == GitForgeReviewMode::RequestChanges {
                                    p.status_negative
                                } else {
                                    p.btn_primary_bg
                                }
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if can_send {
                                p.btn_primary_ink
                            } else {
                                p.text_muted
                            })
                            .cursor_pointer()
                            .child(if mode == GitForgeReviewMode::RequestChanges {
                                "Submit changes request"
                            } else {
                                "Post comment"
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.submit_gitforge_comment_or_review(cx);
                            })),
                    ),
            );

        box_el.child(composer)
    }

    fn render_gitforge_commits_tab(&self, detail: &PullRequestDetail) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mut list = div().flex().flex_col();
        if detail.commits.is_empty() {
            return list.child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("No commits."),
            );
        }
        for c in &detail.commits {
            let first_line = c.message.lines().next().unwrap_or("").to_string();
            list = list.child(
                div()
                    .py(px(10.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(first_line),
                            )
                            .child(div().text_size(px(11.5)).text_color(p.text_muted).child({
                                let rel = format_relative_time(c.created_at, current_epoch_ms());
                                if rel.is_empty() {
                                    c.author_name.clone()
                                } else {
                                    format!("{} · {rel}", c.author_name)
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(p.bg_raised)
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(c.short_sha.clone()),
                    ),
            );
        }
        list
    }

    fn render_gitforge_files_tab(&self, detail: &PullRequestDetail, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let mut list = div().flex().flex_col().gap(px(6.0));
        if detail.files.is_empty() {
            return list.child(
                div()
                    .text_size(px(12.5))
                    .text_color(p.text_muted)
                    .child("No changed files."),
            );
        }

        let now_ms = current_epoch_ms();

        for (idx, file) in detail.files.iter().enumerate() {
            let expanded = gf.expanded_file.as_deref() == Some(file.path.as_str());
            let path = file.path.clone();
            let counts = gf.file_review_counts(&file.path);
            let thread_badge =
                format_file_thread_badge(counts.unresolved_threads, counts.resolved_threads);
            let draft_badge = format_file_draft_badge(counts.draft_comments);

            let mut header_right = div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(6.0))
                .text_size(px(10.5));

            if let Some(tb) = thread_badge {
                let is_open = counts.unresolved_threads > 0;
                let badge_col = if is_open { 0xf59e0b } else { 0x22c55e };
                header_right = header_right.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(999.0))
                        .bg(rgb_alpha(badge_col, 0x22))
                        .text_color(rgb(badge_col))
                        .font_weight(FontWeight::MEDIUM)
                        .child(tb),
                );
            }
            if let Some(db) = draft_badge {
                header_right = header_right.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(999.0))
                        .bg(rgb_alpha(0x38bdf8, 0x22))
                        .text_color(rgb(0x38bdf8))
                        .font_weight(FontWeight::MEDIUM)
                        .child(db),
                );
            }

            header_right = header_right
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.0))
                        .text_color(p.diff_add_ink)
                        .child(format!("+{}", file.additions)),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.0))
                        .text_color(p.diff_del_ink)
                        .child(format!("-{}", file.deletions)),
                );

            let mut card = div()
                .rounded(px(7.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!("gf-diff-file-{idx}")))
                        .px(px(12.0))
                        .py(px(8.0))
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.toggle_gitforge_diff_file(path.clone(), cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .min_w(px(0.0))
                                .child(icon(
                                    if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    },
                                    p.text_muted,
                                    px(13.0),
                                ))
                                .child(
                                    div()
                                        .font_family("Menlo")
                                        .text_size(px(11.5))
                                        .text_color(p.text_primary)
                                        .truncate()
                                        .child(file.path.clone()),
                                ),
                        )
                        .child(header_right),
                );

            if expanded {
                let unanchored_threads = gf.unanchored_threads_for_file(&file.path);
                let unanchored_drafts = gf.unanchored_drafts_for_file(&file.path);
                let has_unanchored =
                    !unanchored_threads.is_empty() || !unanchored_drafts.is_empty();

                if gf.file_loading.as_deref() == Some(file.path.as_str()) {
                    card = card.child(
                        div()
                            .p(px(12.0))
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child("Loading patch..."),
                    );
                } else {
                    let mut body = div()
                        .border_t_1()
                        .border_color(p.border_hairline)
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0));

                    if has_unanchored {
                        let mut unanchored_box = div()
                            .mb(px(6.0))
                            .p(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(rgb_alpha(0xf59e0b, 0x55))
                            .bg(rgb_alpha(0xf59e0b, 0x10))
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf59e0b))
                                    .child("Outdated / unanchored review items"),
                            );

                        for thread in &unanchored_threads {
                            unanchored_box =
                                unanchored_box.child(self.render_gitforge_review_thread_card(
                                    detail.summary.number,
                                    thread,
                                    now_ms,
                                    cx,
                                ));
                        }
                        for draft in &unanchored_drafts {
                            unanchored_box = unanchored_box.child(
                                self.render_gitforge_draft_comment_card(draft, now_ms, idx, cx),
                            );
                            if let Some(composer) = gf.inline_composer.as_ref()
                                && composer.editing_comment_id.as_deref() == Some(draft.id.as_str())
                            {
                                unanchored_box = unanchored_box
                                    .child(self.render_gitforge_inline_composer_card(composer, cx));
                            }
                        }

                        body = body.child(unanchored_box);
                    }

                    if let Some(diff) = gf.file_diffs.get(&file.path) {
                        if diff.is_binary {
                            body = body.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_muted)
                                    .child("Binary file."),
                            );
                        } else {
                            for (h_idx, hunk) in diff.hunks.iter().enumerate() {
                                body = body.child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(3.0))
                                        .mt(if h_idx > 0 { px(4.0) } else { px(0.0) })
                                        .rounded(px(3.0))
                                        .bg(p.diff_hunk_bg)
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .text_color(p.diff_hunk_ink)
                                        .child(hunk.header.clone()),
                                );
                                for (l_idx, line) in hunk.lines.iter().enumerate() {
                                    let (bg, fg, prefix) = match line.line_type {
                                        DiffLineType::Add => (p.diff_add_bg, p.diff_add_ink, "+"),
                                        DiffLineType::Del => (p.diff_del_bg, p.diff_del_ink, "-"),
                                        DiffLineType::Context => {
                                            (p.bg_session_detail, p.text_secondary, " ")
                                        }
                                    };
                                    let old_num = if line.old_line > 0 {
                                        line.old_line.to_string()
                                    } else {
                                        String::new()
                                    };
                                    let new_num = if line.new_line > 0 {
                                        line.new_line.to_string()
                                    } else {
                                        String::new()
                                    };
                                    let anchor = diff_line_anchor(line);
                                    let anchors = diff_line_anchors(line);

                                    let mut row = div()
                                        .flex()
                                        .items_start()
                                        .gap(px(4.0))
                                        .px(px(4.0))
                                        .py(px(0.5))
                                        .bg(bg)
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .child(
                                            div()
                                                .w(px(36.0))
                                                .flex_shrink_0()
                                                .text_right()
                                                .text_color(p.text_muted)
                                                .child(old_num),
                                        )
                                        .child(
                                            div()
                                                .w(px(36.0))
                                                .flex_shrink_0()
                                                .text_right()
                                                .text_color(p.text_muted)
                                                .child(new_num),
                                        );

                                    if let Some((a_line, a_side)) = anchor {
                                        let f_path = file.path.clone();
                                        let f_old_path = file.old_path.clone();
                                        row = row.child(
                                            div()
                                                .id(SharedString::from(format!(
                                                    "gf-diff-add-{idx}-{h_idx}-{l_idx}"
                                                )))
                                                .w(px(18.0))
                                                .h(px(16.0))
                                                .flex_shrink_0()
                                                .rounded(px(3.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_size(px(11.0))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(p.text_muted)
                                                .hover(|s| {
                                                    s.bg(p.btn_primary_bg)
                                                        .text_color(p.btn_primary_ink)
                                                })
                                                .child("+")
                                                .on_click(cx.listener(
                                                    move |this, _e, window, cx| {
                                                        this.open_gitforge_inline_composer(
                                                            f_path.clone(),
                                                            f_old_path.clone(),
                                                            a_line,
                                                            a_side,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                        );
                                    } else {
                                        row = row.child(div().w(px(18.0)).flex_shrink_0());
                                    }

                                    row = row.child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_color(fg)
                                            .child(format!("{prefix}{}", line.content)),
                                    );

                                    body = body.child(row);

                                    for (a_line, a_side) in &anchors {
                                        for thread in
                                            gf.threads_for_file_line(&file.path, *a_line, *a_side)
                                        {
                                            body = body.child(
                                                div().pl(px(28.0)).pr(px(4.0)).py(px(4.0)).child(
                                                    self.render_gitforge_review_thread_card(
                                                        detail.summary.number,
                                                        thread,
                                                        now_ms,
                                                        cx,
                                                    ),
                                                ),
                                            );
                                        }
                                        for draft in
                                            gf.drafts_for_file_line(&file.path, *a_line, *a_side)
                                        {
                                            body = body.child(
                                                div().pl(px(28.0)).pr(px(4.0)).py(px(3.0)).child(
                                                    self.render_gitforge_draft_comment_card(
                                                        draft, now_ms, idx, cx,
                                                    ),
                                                ),
                                            );
                                        }
                                    }

                                    if let Some(composer) = gf.inline_composer.as_ref()
                                        && anchors.iter().any(|(a_line, a_side)| {
                                            is_inline_composer_anchored_to(
                                                composer, &file.path, *a_line, *a_side,
                                            )
                                        })
                                    {
                                        body = body.child(
                                            div().pl(px(28.0)).pr(px(4.0)).py(px(4.0)).child(
                                                self.render_gitforge_inline_composer_card(
                                                    composer, cx,
                                                ),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                    }
                    card = card.child(body);
                }
            }
            list = list.child(card);
        }
        list
    }

    fn render_gitforge_review_thread_card(
        &self,
        pr_number: i64,
        thread: &PullRequestReviewThread,
        now_ms: i64,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let is_replying = gf.replying_thread_id.as_deref() == Some(thread.id.as_str());
        let is_busy = gf.thread_action_busy_id.as_deref() == Some(thread.id.as_str());

        let mut header_badges =
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(px(10.5))
                .child(div().font_family("Menlo").text_color(p.text_muted).child(
                    if thread.line > 0 {
                        format!(
                            "L{} ({})",
                            thread.line,
                            if thread.side == ReviewLineSide::Old {
                                "old"
                            } else {
                                "new"
                            }
                        )
                    } else {
                        "thread".to_string()
                    },
                ));

        if thread.is_resolved {
            header_badges = header_badges.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(0x22c55e, 0x22))
                    .text_color(rgb(0x22c55e))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Resolved"),
            );
        }
        if thread.is_outdated {
            header_badges = header_badges.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(0xf59e0b, 0x22))
                    .text_color(rgb(0xf59e0b))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Outdated"),
            );
        }

        let tid_reply = thread.id.clone();
        let tid_resolve = thread.id.clone();
        let resolve_target_id = thread_resolve_target_id(thread);
        let next_resolved = !thread.is_resolved;

        let actions = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id(SharedString::from(format!("gf-thread-reply-{}", thread.id)))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .text_color(p.text_secondary)
                    .child(if is_replying { "Hide reply" } else { "Reply" })
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.toggle_gitforge_thread_reply(tid_reply.clone(), window, cx);
                    })),
            )
            .child(
                div()
                    .id(SharedString::from(format!(
                        "gf-thread-resolve-{}",
                        thread.id
                    )))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_size(px(10.5))
                    .text_color(if thread.is_resolved {
                        p.text_muted
                    } else {
                        rgb(0x22c55e)
                    })
                    .child(if is_busy {
                        "..."
                    } else if thread.is_resolved {
                        "Unresolve"
                    } else {
                        "Resolve"
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.resolve_gitforge_review_thread(
                            tid_resolve.clone(),
                            resolve_target_id.clone(),
                            next_resolved,
                            cx,
                        );
                    })),
            );

        let mut card = div()
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if thread.is_resolved {
                rgb_alpha(0x22c55e, 0x44)
            } else {
                p.border_strong
            })
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(header_badges)
                    .child(actions),
            );

        for (c_ix, c) in thread.comments.iter().enumerate() {
            let comment_md = normalize_pr_body_markdown(&c.body);
            let rel = format_relative_time(c.created_at, now_ms);
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .pt(if c_ix > 0 { px(6.0) } else { px(0.0) })
                    .border_t_1()
                    .border_color(if c_ix > 0 {
                        p.border_hairline
                    } else {
                        tinted(p.border_hairline, 0.0)
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .w(px(20.0))
                                    .h(px(20.0))
                                    .rounded_full()
                                    .bg(p.bg_hover)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(author_initial(&c.author)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(format!("@{}", c.author)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .child(rel),
                            ),
                    )
                    .child(render_markdown_with_ctx(
                        &comment_md,
                        &format!("gf-thread-{pr_number}-{}-{c_ix}", thread.id),
                        p,
                        p.text_primary,
                        MarkdownRenderCtx::default(),
                    )),
            );
        }

        if is_replying {
            card = card.child(
                div()
                    .pt(px(6.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(self.gf_thread_reply_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "gf-thread-reply-cancel-{}",
                                        thread.id
                                    )))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(p.bg_hover)
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child("Cancel")
                                    .on_click(cx.listener(|this, _e, window, cx| {
                                        this.cancel_gitforge_thread_reply(window, cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "gf-thread-reply-send-{}",
                                        thread.id
                                    )))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(4.0))
                                    .bg(p.btn_primary_bg)
                                    .cursor_pointer()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.btn_primary_ink)
                                    .child(if is_busy { "Sending..." } else { "Send Reply" })
                                    .on_click(cx.listener(|this, _e, window, cx| {
                                        this.submit_gitforge_thread_reply(window, cx);
                                    })),
                            ),
                    ),
            );
        }

        card
    }

    fn render_gitforge_draft_comment_card(
        &self,
        draft: &PRDraftComment,
        now_ms: i64,
        file_idx: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (source_col, source_lbl) = match draft.source {
            PRDraftCommentSource::Human => (0x38bdf8, "Human"),
            PRDraftCommentSource::Agent => (0xa855f7, "Agent"),
        };
        let (sev_col, sev_lbl) = draft_severity_badge(draft.severity);
        let body_md = normalize_pr_body_markdown(&draft.body);
        let rel = if draft.created_at > 0 {
            format_relative_time(draft.created_at, now_ms)
        } else {
            String::new()
        };

        let id_toggle = draft.id.clone();
        let id_edit = draft.id.clone();
        let id_del = draft.id.clone();

        let mut header_left = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(5.0))
            .text_size(px(10.5))
            .child(
                div()
                    .id(SharedString::from(format!("gf-draft-inc-{}", draft.id)))
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if draft.included {
                        p.btn_primary_bg
                    } else {
                        p.border_strong
                    })
                    .bg(if draft.included {
                        tinted(p.btn_primary_bg, 0.2)
                    } else {
                        p.bg_raised
                    })
                    .cursor_pointer()
                    .text_color(if draft.included {
                        p.text_primary
                    } else {
                        p.text_muted
                    })
                    .child(if draft.included {
                        "✓ Include"
                    } else {
                        "Skip"
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.toggle_gitforge_draft_comment_included(id_toggle.clone(), cx);
                    })),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(source_col, 0x22))
                    .text_color(rgb(source_col))
                    .font_weight(FontWeight::MEDIUM)
                    .child(source_lbl),
            )
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(sev_col, 0x22))
                    .text_color(rgb(sev_col))
                    .font_weight(FontWeight::MEDIUM)
                    .child(sev_lbl),
            );

        if draft.out_of_diff {
            header_left = header_left.child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .bg(rgb_alpha(0xf59e0b, 0x22))
                    .text_color(rgb(0xf59e0b))
                    .font_weight(FontWeight::MEDIUM)
                    .child("Out of diff"),
            );
        }

        if draft.line > 0 {
            header_left =
                header_left.child(div().font_family("Menlo").text_color(p.text_muted).child(
                    format!(
                        "L{} ({})",
                        draft.line,
                        if draft.side == ReviewLineSide::Old {
                            "old"
                        } else {
                            "new"
                        }
                    ),
                ));
        }
        if !rel.is_empty() {
            header_left = header_left.child(div().text_color(p.text_muted).child(rel));
        }

        let header_right = div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(10.5))
            .child(
                div()
                    .id(SharedString::from(format!("gf-draft-edit-{}", draft.id)))
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_color(p.text_secondary)
                    .child("Edit")
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.open_gitforge_edit_draft_comment(id_edit.clone(), window, cx);
                    })),
            )
            .child(
                div()
                    .id(SharedString::from(format!("gf-draft-del-{}", draft.id)))
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .hover(|s| s.bg(rgb_alpha(0xef4444, 0x22)))
                    .cursor_pointer()
                    .text_color(p.status_negative_ink)
                    .child("Delete")
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.delete_gitforge_draft_comment(id_del.clone(), cx);
                    })),
            );

        div()
            .p(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if draft.included {
                rgb_alpha(source_col, 0x66)
            } else {
                p.border_hairline
            })
            .bg(if draft.included {
                rgb_alpha(source_col, 0x0d)
            } else {
                p.bg_card
            })
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(header_left)
                    .child(header_right),
            )
            .child(render_markdown_with_ctx(
                &body_md,
                &format!("gf-draft-{file_idx}-{}", draft.id),
                p,
                if draft.included {
                    p.text_primary
                } else {
                    p.text_muted
                },
                MarkdownRenderCtx::default(),
            ))
    }

    fn render_gitforge_inline_composer_card(
        &self,
        composer: &GitForgeInlineComposerState,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_editing = composer.is_editing();
        let can_submit = composer.can_submit().is_ok();
        let side_label = if composer.side == ReviewLineSide::Old {
            "old"
        } else {
            "new"
        };

        div()
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.btn_primary_bg)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(format!(
                                "{} · L{} ({side_label})",
                                if is_editing {
                                    "Edit draft comment"
                                } else {
                                    "New draft comment"
                                },
                                composer.line
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child("Saved to review draft"),
                    ),
            )
            .child(self.gf_inline_comment_input.clone())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("gf-inline-composer-cancel")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(p.bg_hover)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child("Cancel")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.cancel_gitforge_inline_composer(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("gf-inline-composer-save")
                            .px(px(10.0))
                            .py(px(3.0))
                            .rounded(px(4.0))
                            .bg(if can_submit {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if can_submit {
                                p.btn_primary_ink
                            } else {
                                p.text_muted
                            })
                            .child(if is_editing { "Update" } else { "Save" })
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.save_gitforge_inline_comment(window, cx);
                            })),
                    ),
            )
    }

    pub(crate) fn open_gitforge_inline_composer(
        &mut self,
        file_path: String,
        old_path: String,
        line: u32,
        side: ReviewLineSide,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state
            .gitforge
            .open_inline_composer(file_path, old_path, line, side);
        self.gf_inline_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let fh = self.gf_inline_comment_input.read(cx).focus_handle().clone();
        window.focus(&fh);
        cx.notify();
    }

    pub(crate) fn open_gitforge_edit_draft_comment(
        &mut self,
        comment_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state.gitforge.open_edit_draft_comment(&comment_id) {
            return;
        }
        let body = self
            .state
            .gitforge
            .inline_composer
            .as_ref()
            .map(|c| c.body_draft.clone())
            .unwrap_or_default();
        self.gf_inline_comment_input.update(cx, |input, cx| {
            input.restore_text(body, cx);
        });
        let fh = self.gf_inline_comment_input.read(cx).focus_handle().clone();
        window.focus(&fh);
        cx.notify();
    }

    pub(crate) fn cancel_gitforge_inline_composer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.gitforge.close_inline_composer();
        self.gf_inline_comment_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn save_gitforge_inline_comment(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let body = self.gf_inline_comment_input.read(cx).content().to_string();
        if let Some(composer) = self.state.gitforge.inline_composer.as_mut() {
            composer.body_draft = body;
        }
        match self.state.gitforge.commit_inline_composer() {
            Ok(_) => {
                self.gf_inline_comment_input.update(cx, |input, cx| {
                    input.restore_text(String::new(), cx);
                });
                window.focus(&self.focus_handle);
                self.state.gitforge.detail_error = None;
                self.persist_gitforge_review_draft(cx);
                cx.notify();
            }
            Err(err) => {
                self.state.gitforge.detail_error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    pub(crate) fn toggle_gitforge_draft_comment_included(
        &mut self,
        comment_id: String,
        cx: &mut Context<Self>,
    ) {
        if self
            .state
            .gitforge
            .toggle_draft_comment_included(&comment_id)
            .is_some()
        {
            self.persist_gitforge_review_draft(cx);
            cx.notify();
        }
    }

    pub(crate) fn delete_gitforge_draft_comment(
        &mut self,
        comment_id: String,
        cx: &mut Context<Self>,
    ) {
        if self.state.gitforge.delete_draft_comment(&comment_id) {
            if self.state.gitforge.inline_composer.is_none() {
                self.gf_inline_comment_input.update(cx, |input, cx| {
                    input.restore_text(String::new(), cx);
                });
            }
            self.persist_gitforge_review_draft(cx);
            cx.notify();
        }
    }

    pub(crate) fn persist_gitforge_review_draft(&mut self, cx: &mut Context<Self>) {
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(draft) = self.state.gitforge.review_draft.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.detail_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };
        self.state.gitforge.draft_saving = true;
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.save_review_draft(&repo_id_bg, number, draft) })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id, number)) {
                    return;
                }
                view.state.gitforge.draft_saving = false;
                match res {
                    Ok(saved) => {
                        view.state.gitforge.review_draft = Some(saved);
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn toggle_gitforge_thread_reply(
        &mut self,
        thread_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.gitforge.replying_thread_id.as_deref() == Some(thread_id.as_str()) {
            self.cancel_gitforge_thread_reply(window, cx);
            return;
        }
        self.state.gitforge.open_thread_reply(thread_id);
        self.gf_thread_reply_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        let fh = self.gf_thread_reply_input.read(cx).focus_handle().clone();
        window.focus(&fh);
        cx.notify();
    }

    pub(crate) fn cancel_gitforge_thread_reply(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.state.gitforge.close_thread_reply();
        self.gf_thread_reply_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn submit_gitforge_thread_reply(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reply_text = self.gf_thread_reply_input.read(cx).content().to_string();
        self.state.gitforge.thread_reply_draft = reply_text.clone();
        if let Err(err) = self.state.gitforge.can_submit_thread_reply() {
            self.state.gitforge.detail_error = Some(err.to_string());
            cx.notify();
            return;
        }
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(thread_id) = self.state.gitforge.replying_thread_id.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.detail_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };

        self.state.gitforge.thread_action_busy_id = Some(thread_id.clone());
        self.state.gitforge.detail_error = None;
        window.focus(&self.focus_handle);
        cx.notify();

        let repo_id_bg = repo_id.clone();
        let tid_bg = thread_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.reply_review_thread(&repo_id_bg, number, &tid_bg, reply_text.trim())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id.clone(), number)) {
                    return;
                }
                view.state.gitforge.thread_action_busy_id = None;
                match res {
                    Ok(()) => {
                        view.state.gitforge.close_thread_reply();
                        view.gf_thread_reply_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.gitforge.notice = Some("Reply posted.".to_string());
                        view.load_gitforge_pr_detail(repo_id, number, cx);
                    }
                    Err(GitForgeError::NotSupported(msg)) => {
                        view.state.gitforge.notice =
                            Some(format!("Replying to threads is not supported here: {msg}"));
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn resolve_gitforge_review_thread(
        &mut self,
        thread_id: String,
        resolve_target_id: String,
        resolved: bool,
        cx: &mut Context<Self>,
    ) {
        if self.state.gitforge.thread_action_busy_id.is_some() {
            return;
        }
        let Some((repo_id, number)) = self.state.gitforge.selected_pr.clone() else {
            return;
        };
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.detail_error = Some("Embedded server is not ready.".to_string());
            cx.notify();
            return;
        };

        self.state.gitforge.thread_action_busy_id = Some(thread_id);
        self.state.gitforge.detail_error = None;
        cx.notify();

        let repo_id_bg = repo_id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.resolve_review_thread(&repo_id_bg, number, &resolve_target_id, resolved)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.state.gitforge.selected_pr.as_ref() != Some(&(repo_id.clone(), number)) {
                    return;
                }
                view.state.gitforge.thread_action_busy_id = None;
                match res {
                    Ok(()) => {
                        view.state.gitforge.notice = Some(if resolved {
                            "Thread resolved.".to_string()
                        } else {
                            "Thread unresolved.".to_string()
                        });
                        view.load_gitforge_pr_detail(repo_id, number, cx);
                    }
                    Err(GitForgeError::NotSupported(msg)) => {
                        view.state.gitforge.notice =
                            Some(format!("Resolving threads is not supported here: {msg}"));
                    }
                    Err(err) => {
                        view.state.gitforge.detail_error = Some(err.to_string());
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_gitforge_accounts_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let is_accounts_tab = gf.accounts_tab == GitForgeAccountsTab::Accounts;

        let mut modal = div()
            .id("gitforge-accounts-modal-dialog")
            .w(px(680.0))
            .max_w_full()
            .max_h(px(620.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("GitHub / GitLab Accounts & Watched Repos"),
                    )
                    .child(
                        div()
                            .id("gf-accounts-modal-close")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .child("Close")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.clear_gitforge_sensitive_inputs(cx);
                                this.close_active_modal(window, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("gf-modal-tab-accounts")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(if is_accounts_tab {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(12.0))
                            .text_color(if is_accounts_tab {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child(format!("PAT Accounts ({})", gf.accounts.len()))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.gitforge.accounts_tab = GitForgeAccountsTab::Accounts;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("gf-modal-tab-repos")
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(if !is_accounts_tab {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(12.0))
                            .text_color(if !is_accounts_tab {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child(format!("Watched Repos ({})", gf.watched_repos.len()))
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.gitforge.accounts_tab = GitForgeAccountsTab::Repos;
                                cx.notify();
                            })),
                    ),
            );

        let mut body = div()
            .w_full()
            .min_w_0()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0));

        if let Some(err) = &gf.modal_error {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }
        if let Some(notice) = &gf.modal_notice {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0x22c55e, 0.133, p))
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0x86efac, p))
                    .child(notice.clone()),
            );
        }

        if is_accounts_tab {
            body = body.child(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("gf-prov-gh")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .bg(if gf.new_account_provider == GitProvider::Github {
                                        p.btn_primary_bg
                                    } else {
                                        p.bg_hover
                                    })
                                    .text_size(px(12.0))
                                    .text_color(if gf.new_account_provider == GitProvider::Github {
                                        p.btn_primary_ink
                                    } else {
                                        p.text_secondary
                                    })
                                    .cursor_pointer()
                                    .child("GitHub")
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.gitforge.new_account_provider =
                                            GitProvider::Github;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("gf-prov-gl")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(5.0))
                                    .bg(if gf.new_account_provider == GitProvider::Gitlab {
                                        p.btn_primary_bg
                                    } else {
                                        p.bg_hover
                                    })
                                    .text_size(px(12.0))
                                    .text_color(if gf.new_account_provider == GitProvider::Gitlab {
                                        p.btn_primary_ink
                                    } else {
                                        p.text_secondary
                                    })
                                    .cursor_pointer()
                                    .child("GitLab")
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.gitforge.new_account_provider =
                                            GitProvider::Gitlab;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(self.gf_account_label_input.clone())
                    .child(self.gf_account_base_url_input.clone())
                    .child(self.gf_account_token_input.clone())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("gf-add-account-submit")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(p.btn_primary_bg)
                                    .text_size(px(12.0))
                                    .text_color(p.btn_primary_ink)
                                    .cursor_pointer()
                                    .child(if gf.modal_busy {
                                        "Verifying..."
                                    } else if gf.editing_account_id.is_some() {
                                        "Update account"
                                    } else {
                                        "Connect account"
                                    })
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.submit_add_gitforge_account(cx);
                                    })),
                            )
                            .child(
                                div()
                                    .id("gf-import-cli-token")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .cursor_pointer()
                                    .child(if gf.cli_token_loading {
                                        "Reading CLI..."
                                    } else if gf.new_account_provider == GitProvider::Github {
                                        "Import from gh CLI"
                                    } else {
                                        "Import from glab CLI"
                                    })
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.import_cli_token_for_gitforge(cx);
                                    })),
                            )
                            .when(gf.editing_account_id.is_some(), |el| {
                                el.child(
                                    div()
                                        .id("gf-cancel-edit-acc")
                                        .px(px(10.0))
                                        .py(px(6.0))
                                        .rounded(px(6.0))
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .cursor_pointer()
                                        .child("Cancel edit")
                                        .on_click(cx.listener(|this, _e, _w, cx| {
                                            this.cancel_edit_gitforge_account(cx);
                                        })),
                                )
                            }),
                    ),
            );

            for acc in &gf.accounts {
                let aid = acc.id.clone();
                let aid_verify = acc.id.clone();
                let acc_for_edit = acc.clone();
                body = body.child(
                    div()
                        .p(px(10.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(format!(
                                            "[{}] {} (@{})",
                                            acc.provider.display_name(),
                                            acc.label,
                                            acc.username
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(acc.web_url.clone()),
                                )
                                .when(!acc.last_error.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(crate::theme::status_ink_for_hex(
                                                0xfca5a5, p,
                                            ))
                                            .child(format!("Error: {}", acc.last_error)),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("gf-verify-acc-{}", acc.id)))
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(p.border_strong)
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .cursor_pointer()
                                        .child("Re-check")
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.reverify_gitforge_account(aid_verify.clone(), cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("gf-edit-acc-{}", acc.id)))
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(p.border_strong)
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .cursor_pointer()
                                        .child("Edit")
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.start_edit_gitforge_account(
                                                acc_for_edit.clone(),
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("gf-del-acc-{}", acc.id)))
                                        .px(px(8.0))
                                        .py(px(4.0))
                                        .rounded(px(5.0))
                                        .border_1()
                                        .border_color(p.status_negative_border)
                                        .text_size(px(11.0))
                                        .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                                        .cursor_pointer()
                                        .child("Delete")
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.delete_gitforge_account(aid.clone(), cx);
                                        })),
                                ),
                        ),
                );
            }
        } else {
            // Repos tab: pick account, search remote repos, manage watched repos
            if !gf.accounts.is_empty() {
                let mut acc_row = div().flex().flex_wrap().gap(px(6.0));
                for acc in &gf.accounts {
                    let aid = acc.id.clone();
                    let active = gf.picker_account_id.as_deref() == Some(acc.id.as_str());
                    acc_row = acc_row.child(
                        div()
                            .id(SharedString::from(format!("gf-pick-acc-{}", acc.id)))
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(5.0))
                            .bg(if active { p.btn_primary_bg } else { p.bg_hover })
                            .text_size(px(11.0))
                            .text_color(if active {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child(format!("{} · {}", acc.provider.display_name(), acc.label))
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.state.gitforge.picker_account_id = Some(aid.clone());
                                this.state.gitforge.remote_repos.clear();
                                this.state.gitforge.namespaces.clear();
                                this.state.gitforge.create_repo_namespace.clear();
                                if this.state.gitforge.show_create_repo {
                                    this.load_gitforge_namespaces(cx);
                                }
                                cx.notify();
                            })),
                    );
                }
                acc_row = acc_row.child(
                    div()
                        .id("gf-toggle-create-repo-btn")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .text_size(px(11.0))
                        .text_color(p.text_primary)
                        .cursor_pointer()
                        .child(if gf.show_create_repo {
                            "Hide new repo form"
                        } else {
                            "+ New repository"
                        })
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            let next = !this.state.gitforge.show_create_repo;
                            this.state.gitforge.show_create_repo = next;
                            if next && this.state.gitforge.namespaces.is_empty() {
                                this.load_gitforge_namespaces(cx);
                            }
                            cx.notify();
                        })),
                );
                body = body.child(acc_row);

                if gf.show_create_repo {
                    let mut ns_row = div().flex().flex_wrap().gap(px(6.0)).items_center();
                    ns_row = ns_row.child(
                        div()
                            .id("gf-ns-default")
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(if gf.create_repo_namespace.is_empty() {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(11.0))
                            .text_color(if gf.create_repo_namespace.is_empty() {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child("Default (Personal)")
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.gitforge.create_repo_namespace.clear();
                                cx.notify();
                            })),
                    );
                    for ns in &gf.namespaces {
                        let ns_id = ns.id.clone();
                        let active = gf.create_repo_namespace == ns.id;
                        ns_row = ns_row.child(
                            div()
                                .id(SharedString::from(format!("gf-ns-{}", ns.id)))
                                .px(px(7.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(if active { p.btn_primary_bg } else { p.bg_hover })
                                .text_size(px(11.0))
                                .text_color(if active {
                                    p.btn_primary_ink
                                } else {
                                    p.text_secondary
                                })
                                .cursor_pointer()
                                .child(format!("{} ({})", ns.full_path, ns.kind))
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.state.gitforge.create_repo_namespace = ns_id.clone();
                                    cx.notify();
                                })),
                        );
                    }
                    let created_url_opt = gf.last_created_repo_url.clone();
                    body = body.child(
                        div()
                            .p(px(10.0))
                            .rounded(px(8.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_card)
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(if gf.namespaces_loading {
                                        "Create new repository (loading namespaces...)"
                                    } else {
                                        "Create new repository"
                                    }),
                            )
                            .child(ns_row)
                            .child(self.gf_create_repo_name_input.clone())
                            .child(self.gf_create_repo_desc_input.clone())
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(10.0))
                                    .child(
                                        div()
                                            .id("gf-cr-private")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if gf.create_repo_private {
                                                p.btn_primary_bg
                                            } else {
                                                p.bg_hover
                                            })
                                            .text_size(px(11.0))
                                            .text_color(if gf.create_repo_private {
                                                p.btn_primary_ink
                                            } else {
                                                p.text_secondary
                                            })
                                            .cursor_pointer()
                                            .child(if gf.create_repo_private {
                                                "✓ Private"
                                            } else {
                                                "Public"
                                            })
                                            .on_click(cx.listener(|this, _e, _w, cx| {
                                                this.state.gitforge.create_repo_private =
                                                    !this.state.gitforge.create_repo_private;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("gf-cr-readme")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if gf.create_repo_auto_init {
                                                p.btn_primary_bg
                                            } else {
                                                p.bg_hover
                                            })
                                            .text_size(px(11.0))
                                            .text_color(if gf.create_repo_auto_init {
                                                p.btn_primary_ink
                                            } else {
                                                p.text_secondary
                                            })
                                            .cursor_pointer()
                                            .child(if gf.create_repo_auto_init {
                                                "✓ Initialize with README"
                                            } else {
                                                "Initialize with README"
                                            })
                                            .on_click(cx.listener(|this, _e, _w, cx| {
                                                this.state.gitforge.create_repo_auto_init =
                                                    !this.state.gitforge.create_repo_auto_init;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("gf-cr-watch")
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .bg(if gf.create_repo_watch {
                                                p.btn_primary_bg
                                            } else {
                                                p.bg_hover
                                            })
                                            .text_size(px(11.0))
                                            .text_color(if gf.create_repo_watch {
                                                p.btn_primary_ink
                                            } else {
                                                p.text_secondary
                                            })
                                            .cursor_pointer()
                                            .child(if gf.create_repo_watch {
                                                "✓ Auto-watch PRs/MRs"
                                            } else {
                                                "Auto-watch PRs/MRs"
                                            })
                                            .on_click(cx.listener(|this, _e, _w, cx| {
                                                this.state.gitforge.create_repo_watch =
                                                    !this.state.gitforge.create_repo_watch;
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .child(
                                        div()
                                            .id("gf-cr-submit")
                                            .px(px(10.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(p.btn_primary_bg)
                                            .text_size(px(12.0))
                                            .text_color(p.btn_primary_ink)
                                            .cursor_pointer()
                                            .child(if gf.modal_busy {
                                                "Creating..."
                                            } else {
                                                "Create repository"
                                            })
                                            .on_click(cx.listener(|this, _e, _w, cx| {
                                                this.submit_create_remote_repo(cx);
                                            })),
                                    )
                                    .when_some(created_url_opt, |el, url| {
                                        el.child(
                                            div()
                                                .id("gf-cr-open-url")
                                                .px(px(10.0))
                                                .py(px(5.0))
                                                .rounded(px(6.0))
                                                .border_1()
                                                .border_color(p.border_strong)
                                                .text_size(px(11.5))
                                                .text_color(p.text_primary)
                                                .cursor_pointer()
                                                .child("Open in browser")
                                                .on_click(cx.listener(
                                                    move |_this, _e, _w, _cx| {
                                                        open_external_url_safe(&url);
                                                    },
                                                )),
                                        )
                                    }),
                            ),
                    );
                }

                body = body.child(
                    div()
                        .flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.gf_remote_query_input.clone()),
                        )
                        .child(
                            div()
                                .id("gf-load-remote-repos-btn")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(p.btn_primary_bg)
                                .text_size(px(12.0))
                                .text_color(p.btn_primary_ink)
                                .cursor_pointer()
                                .child(if gf.remote_repos_loading {
                                    "Loading..."
                                } else {
                                    "Search repos"
                                })
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.load_gitforge_remote_repos(cx);
                                })),
                        ),
                );

                for (idx, cand) in gf.remote_repos.iter().take(25).enumerate() {
                    let full_name = cand.full_name.clone();
                    let label = if cand.local_project_name.is_empty() {
                        cand.full_name.clone()
                    } else {
                        format!("{}  [Local: {}]", cand.full_name, cand.local_project_name)
                    };
                    body = body.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(p.text_secondary)
                                    .child(label),
                            )
                            .child(if cand.already_watched {
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child("Watching")
                                    .into_any_element()
                            } else {
                                div()
                                    .id(SharedString::from(format!("gf-watch-cand-{idx}")))
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(5.0))
                                    .bg(p.btn_primary_bg)
                                    .text_size(px(11.0))
                                    .text_color(p.btn_primary_ink)
                                    .cursor_pointer()
                                    .child("+ Watch")
                                    .on_click(cx.listener(move |this, _e, _w, cx| {
                                        this.watch_gitforge_repo(full_name.clone(), cx);
                                    }))
                                    .into_any_element()
                            }),
                    );
                }
            }

            if !gf.watched_repos.is_empty() {
                body = body.child(
                    div()
                        .mt(px(8.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child("Watched repositories"),
                );
                for repo in &gf.watched_repos {
                    let rid_toggle = repo.id.clone();
                    let rid_del = repo.id.clone();
                    let next_notify = !repo.notify_new_pr;
                    body = body.child(
                        div()
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_size(px(12.0)).text_color(p.text_primary).child(
                                format!(
                                    "[{}] {} ({} open)",
                                    repo.provider.display_name(),
                                    repo.full_name,
                                    repo.open_pr_count
                                ),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(6.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "gf-toggle-push-{}",
                                                repo.id
                                            )))
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(p.border_strong)
                                            .text_size(px(11.0))
                                            .text_color(if repo.notify_new_pr {
                                                crate::theme::status_ink_for_hex(0x86efac, p)
                                            } else {
                                                p.text_muted
                                            })
                                            .cursor_pointer()
                                            .child(if repo.notify_new_pr {
                                                "Push: On"
                                            } else {
                                                "Push: Off"
                                            })
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.toggle_gitforge_repo_notify(
                                                    rid_toggle.clone(),
                                                    next_notify,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "gf-del-repo-{}",
                                                repo.id
                                            )))
                                            .px(px(8.0))
                                            .py(px(3.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(p.status_negative_border)
                                            .text_size(px(11.0))
                                            .text_color(crate::theme::status_ink_for_hex(
                                                0xfca5a5, p,
                                            ))
                                            .cursor_pointer()
                                            .child("Remove")
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.remove_gitforge_watched_repo(
                                                    rid_del.clone(),
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
            }
        }

        modal = modal.child(
            div()
                .id("gf-accounts-modal-body")
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .overflow_x_hidden()
                .child(body),
        );
        modal
    }

    pub(crate) fn render_gitforge_merge_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let Some(dialog) = self.state.gitforge.merge_dialog.as_ref() else {
            return div().id("gitforge-merge-empty");
        };
        let pfx = pr_number_prefix(dialog.pr.provider);
        let mut method_row = div().flex().gap(px(6.0));
        for method in &dialog.allowed_methods {
            let m = method.clone();
            let active = dialog.selected_method == *method;
            method_row = method_row.child(
                div()
                    .id(SharedString::from(format!("gf-merge-method-{method}")))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(if active { p.btn_primary_bg } else { p.bg_hover })
                    .text_size(px(12.0))
                    .text_color(if active {
                        p.btn_primary_ink
                    } else {
                        p.text_secondary
                    })
                    .cursor_pointer()
                    .child(method.clone())
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(d) = this.state.gitforge.merge_dialog.as_mut() {
                            d.selected_method = m.clone();
                        }
                        cx.notify();
                    })),
            );
        }

        let mut body = div()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(format!(
                        "Confirm Merge {pfx}{} · {}",
                        dialog.pr.number, dialog.pr.repo_full_name
                    )),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "{} ({} → {})",
                        dialog.pr.title, dialog.pr.source_branch, dialog.pr.target_branch
                    )),
            );

        if dialog.pr.ci_status == "failed" {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child("Warning: CI / Pipeline is failing!"),
            );
        }
        if let Some(err) = &dialog.error {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        body = body.child(method_row);

        if dialog.can_delete_branch {
            body = body.child(
                div()
                    .id("gf-merge-del-branch-toggle")
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "[{}] Delete source branch after merge",
                        if dialog.delete_branch { "x" } else { " " }
                    ))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        if let Some(d) = this.state.gitforge.merge_dialog.as_mut() {
                            d.delete_branch = !d.delete_branch;
                        }
                        cx.notify();
                    })),
            );
        }

        body = body.child(self.gf_merge_message_input.clone()).child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    div()
                        .id("gf-merge-cancel")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .text_size(px(12.0))
                        .text_color(p.text_secondary)
                        .cursor_pointer()
                        .child("Cancel")
                        .on_click(cx.listener(|this, _e, window, cx| {
                            this.state.gitforge.merge_dialog = None;
                            this.close_active_modal(window, cx);
                        })),
                )
                .child(
                    div()
                        .id("gf-merge-confirm")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(p.btn_primary_bg)
                        .text_size(px(12.0))
                        .text_color(p.btn_primary_ink)
                        .cursor_pointer()
                        .child(if dialog.busy {
                            "Merging..."
                        } else {
                            "Confirm Merge"
                        })
                        .on_click(cx.listener(|this, _e, window, cx| {
                            this.confirm_gitforge_merge(window, cx);
                        })),
                ),
        );

        div()
            .id("gitforge-merge-modal-dialog")
            .w(px(460.0))
            .max_w_full()
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .child(body)
    }

    pub(crate) fn render_gitforge_cherry_pick_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let Some(dialog) = self.state.gitforge.cherry_pick_dialog.as_ref() else {
            return div().id("gitforge-cp-empty");
        };
        let filtered = self.state.gitforge.filtered_cherry_pick_branches();

        let mut body = div()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(format!(
                        "Cherry-pick !{} · {}",
                        dialog.pr.number, dialog.pr.repo_full_name
                    )),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(dialog.pr.title.clone()),
            );

        if let Some(err) = &dialog.error {
            body = body.child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.133, p))
                    .text_size(px(12.0))
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        body = body.child(self.gf_branch_search_input.clone());

        let mut list = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
        if dialog.branches_loading {
            list = list.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Loading branches..."),
            );
        } else {
            for (idx, b) in filtered.into_iter().take(30).enumerate() {
                let same_target = b.name == dialog.pr.target_branch;
                let active = dialog.selected_branch == b.name;
                let bname = b.name.clone();
                let mut opt = div()
                    .id(SharedString::from(format!("gf-cp-br-{idx}")))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if active {
                        p.focus_ring
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        crate::theme::status_tint_for_hex(0x3b82f6, 0.133, p)
                    } else {
                        p.bg_card
                    })
                    .flex()
                    .justify_between()
                    .text_size(px(12.0))
                    .text_color(if same_target {
                        p.text_muted
                    } else {
                        p.text_secondary
                    })
                    .child(b.name.clone())
                    .child(if same_target {
                        "Source branch"
                    } else if b.default {
                        "default"
                    } else if b.protected {
                        "protected"
                    } else {
                        ""
                    });
                if !same_target {
                    opt = opt
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            if let Some(d) = this.state.gitforge.cherry_pick_dialog.as_mut() {
                                d.selected_branch = bname.clone();
                            }
                            cx.notify();
                        }));
                }
                list = list.child(opt);
            }
        }
        body = body
            .child(
                div()
                    .id("gf-cp-branch-list")
                    .w_full()
                    .max_h(px(200.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .track_scroll(&self.gf_cherry_pick_scroll)
                    .child(list),
            )
            .child(
                div()
                    .id("gf-cp-create-mr-toggle")
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "[{}] Create a new Merge Request with these changes",
                        if dialog.create_merge_request {
                            "x"
                        } else {
                            " "
                        }
                    ))
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        if let Some(d) = this.state.gitforge.cherry_pick_dialog.as_mut() {
                            d.create_merge_request = !d.create_merge_request;
                        }
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("gf-cp-cancel")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .child("Cancel")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.state.gitforge.cherry_pick_dialog = None;
                                this.close_active_modal(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("gf-cp-confirm")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(crate::theme::status_tint_for_hex(0x7c3aed, 0.45, p))
                            .bg(crate::theme::status_tint_for_hex(0x7c3aed, 0.16, p))
                            .text_size(px(12.0))
                            .text_color(crate::theme::status_ink_for_hex(0xc4b5fd, p))
                            .cursor_pointer()
                            .child(if dialog.busy {
                                "Processing..."
                            } else {
                                "Cherry-pick"
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.confirm_gitforge_cherry_pick(cx);
                            })),
                    ),
            );

        div()
            .id("gitforge-cp-modal-dialog")
            .w(px(460.0))
            .max_w_full()
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .child(body)
    }

    pub(crate) fn render_gitforge_agent_review_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let Some(modal) = self.state.gitforge.agent_review_modal.as_ref() else {
            return div().id("gitforge-agent-review-empty");
        };
        let subtitle = self
            .state
            .gitforge
            .detail
            .as_ref()
            .map(|d| {
                let s = &d.summary;
                format!(
                    "{} {}{} · {}",
                    short_repo_name(&s.repo_full_name),
                    pr_number_prefix(s.provider),
                    s.number,
                    s.title
                )
            })
            .or_else(|| {
                self.state
                    .gitforge
                    .selected_pr
                    .as_ref()
                    .map(|(rid, num)| format!("{rid} #{num}"))
            })
            .unwrap_or_default();
        let hover_bg = p.bg_hover;
        let enabled_agents = self.state.enabled_agents();
        let mut agent_chips = div().flex().flex_wrap().gap(px(6.0));
        for agent in &enabled_agents {
            let active = modal.agent.as_deref() == Some(agent.as_str());
            let agent_id = agent.as_str().to_string();
            let chip_id = SharedString::from(format!("gf-agent-review-agent-{}", agent.as_str()));
            agent_chips = agent_chips.child(
                div()
                    .id(chip_id)
                    .px(px(9.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        tinted(p.accent_primary, 0.16)
                    } else {
                        p.bg_card
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .child(agent.display_name().to_string())
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(m) = this.state.gitforge.agent_review_modal.as_mut() {
                            m.set_agent(Some(agent_id.clone()));
                        }
                        cx.notify();
                    })),
            );
        }

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child("Strictly read-only review using a local worktree when available, or diff_only mode otherwise."),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Agent"),
                    )
                    .child(if enabled_agents.is_empty() {
                        div()
                            .px(px(10.0))
                            .py(px(7.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(crate::theme::status_tint_for_hex(0xf59e0b, 0.45, p))
                            .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.12, p))
                            .text_size(px(12.0))
                            .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                            .child("No coding agents are enabled in Settings.")
                    } else {
                        agent_chips
                    }),
            );

        if let Some(selected_agent) = modal
            .agent
            .as_deref()
            .and_then(AgentType::from_non_empty_str)
            .filter(|a| !matches!(a, AgentType::Other(_)))
        {
            let models = self.state.models_for_agent(&selected_agent);
            if !models.is_empty() {
                let default_active = modal.model.is_none();
                let mut model_chips = div().flex().flex_wrap().gap(px(6.0)).child(
                    div()
                        .id("gf-agent-review-model-default")
                        .px(px(8.0))
                        .py(px(3.5))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if default_active {
                            p.accent_primary
                        } else {
                            p.border_hairline
                        })
                        .bg(if default_active {
                            tinted(p.accent_primary, 0.16)
                        } else {
                            p.bg_card
                        })
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(if default_active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .child("Default")
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            if let Some(m) = this.state.gitforge.agent_review_modal.as_mut() {
                                m.set_model(None);
                            }
                            cx.notify();
                        })),
                );
                for info in models {
                    let active = modal.model.as_deref() == Some(info.id.as_str());
                    let model_id = info.id.clone();
                    let label = if info.name.trim().is_empty() {
                        info.id.clone()
                    } else {
                        info.name.clone()
                    };
                    let chip_id = SharedString::from(format!("gf-agent-review-model-{}", info.id));
                    model_chips = model_chips.child(
                        div()
                            .id(chip_id)
                            .px(px(8.0))
                            .py(px(3.5))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(if active {
                                p.accent_primary
                            } else {
                                p.border_hairline
                            })
                            .bg(if active {
                                tinted(p.accent_primary, 0.16)
                            } else {
                                p.bg_card
                            })
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(if active {
                                p.text_primary
                            } else {
                                p.text_secondary
                            })
                            .child(label)
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                if let Some(m) = this.state.gitforge.agent_review_modal.as_mut() {
                                    m.set_model(Some(model_id.clone()));
                                }
                                cx.notify();
                            })),
                    );
                }
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child("Model"),
                        )
                        .child(
                            div()
                                .id("gf-agent-review-model-scroll")
                                .max_h(px(140.0))
                                .overflow_y_scroll()
                                .overflow_x_hidden()
                                .child(model_chips),
                        ),
                );
            }
        }

        let mut preset_chips = div().flex().flex_wrap().gap(px(6.0));
        for preset in PR_REVIEW_FOCUS_PRESETS {
            let active = modal.focus_preset == preset;
            let chip_id = SharedString::from(format!("gf-agent-review-preset-{preset:?}"));
            preset_chips = preset_chips.child(
                div()
                    .id(chip_id)
                    .px(px(9.0))
                    .py(px(4.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        tinted(p.accent_primary, 0.16)
                    } else {
                        p.bg_card
                    })
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .child(preset.label())
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(m) = this.state.gitforge.agent_review_modal.as_mut() {
                            m.set_focus_preset(preset);
                        }
                        cx.notify();
                    })),
            );
        }

        let preset_hint = if modal.focus_preset == ReviewFocusPreset::Custom {
            "Provide custom instructions below."
        } else {
            modal.focus_preset.default_instructions()
        };
        let instructions_label = if modal.focus_preset == ReviewFocusPreset::Custom {
            "Custom review instructions (required)"
        } else {
            "Extra instructions (optional)"
        };

        body = body
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Review focus"),
                    )
                    .child(preset_chips)
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(preset_hint),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(instructions_label),
                    )
                    .child(self.gf_agent_review_instructions_input.clone()),
            );

        if let Some(err) = &modal.error {
            body = body.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_size(px(12.0))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        let submit_disabled =
            modal.busy || validate_and_build_pr_agent_review_request(&self.state).is_err();
        let mut submit_btn = div()
            .id("gf-agent-review-submit")
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .bg(if submit_disabled {
                p.bg_card
            } else {
                p.btn_primary_bg
            })
            .border_1()
            .border_color(if submit_disabled {
                p.border_hairline
            } else {
                p.btn_primary_bg
            })
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if submit_disabled {
                p.text_muted
            } else {
                p.btn_primary_ink
            })
            .child(if modal.busy {
                "Starting..."
            } else {
                "Start Agent Review"
            });
        if !submit_disabled {
            submit_btn = submit_btn
                .cursor_pointer()
                .hover(|s| s.bg(p.btn_primary_hover))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.submit_gitforge_agent_review(cx);
                }));
        }

        div()
            .id("gitforge-agent-review-modal-dialog")
            .w(px(540.0))
            .max_w_full()
            .max_h(px(640.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(icon(IconName::Bot, p.accent_primary, px(16.0)))
                                    .child("Ask Agent to Review"),
                            )
                            .when(!subtitle.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .truncate()
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(
                        ui_kit::icon_button(
                            "gf-agent-review-close",
                            IconName::X,
                            px(24.0),
                            px(13.0),
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _e, window, cx| {
                            this.close_active_modal(window, cx);
                        })),
                    ),
            )
            .child(
                div()
                    .id("gf-agent-review-modal-body")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(18.0))
                    .child(body),
            )
            .child(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("gf-agent-review-cancel")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("Cancel")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.close_active_modal(window, cx);
                            })),
                    )
                    .child(submit_btn),
            )
    }

    pub(crate) fn render_gitforge_submit_review_modal(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let Some(modal) = gf.submit_review_modal.as_ref() else {
            return div().id("gitforge-submit-review-empty");
        };
        let (total, included, human_count, agent_count, out_of_diff_included) = gf.draft_counts();
        let excluded = total.saturating_sub(included);
        let subtitle = gf
            .detail
            .as_ref()
            .map(|d| {
                let s = &d.summary;
                format!(
                    "{} {}{} · {}",
                    short_repo_name(&s.repo_full_name),
                    pr_number_prefix(s.provider),
                    s.number,
                    s.title
                )
            })
            .or_else(|| {
                gf.selected_pr
                    .as_ref()
                    .map(|(rid, num)| format!("{rid} #{num}"))
            })
            .unwrap_or_default();
        let hover_bg = p.bg_hover;

        let mut verdict_row = div().flex().items_center().gap(px(6.0));
        for (verdict, id, label) in [
            (
                PRReviewVerdict::Comment,
                "gf-submit-verdict-comment",
                "Comment",
            ),
            (
                PRReviewVerdict::Approve,
                "gf-submit-verdict-approve",
                "Approve",
            ),
            (
                PRReviewVerdict::RequestChanges,
                "gf-submit-verdict-request-changes",
                "Request changes",
            ),
        ] {
            let active = modal.verdict == verdict;
            let (active_border, active_bg, active_ink) = match verdict {
                PRReviewVerdict::Approve => (
                    p.status_positive_border,
                    p.status_positive_surface,
                    p.status_positive_ink,
                ),
                PRReviewVerdict::RequestChanges => (
                    p.status_negative_border,
                    p.status_negative_surface,
                    p.status_negative_ink,
                ),
                PRReviewVerdict::Comment => (
                    p.accent_primary,
                    tinted(p.accent_primary, 0.16),
                    p.text_primary,
                ),
            };
            verdict_row = verdict_row.child(
                div()
                    .id(id)
                    .flex_1()
                    .px(px(10.0))
                    .py(px(6.5))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(if active {
                        active_border
                    } else {
                        p.border_hairline
                    })
                    .bg(if active { active_bg } else { p.bg_card })
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .justify_center()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active { active_ink } else { p.text_secondary })
                    .child(label)
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        if let Some(m) = this.state.gitforge.submit_review_modal.as_mut() {
                            m.set_verdict(verdict);
                        }
                        cx.notify();
                    })),
            );
        }

        let summary_line = if total > 0 {
            let mut text = format!(
                "{included} included inline comment{} (Human {human_count} · Agent {agent_count})",
                if included == 1 { "" } else { "s" }
            );
            if excluded > 0 {
                text.push_str(&format!(" · {excluded} excluded"));
            }
            text
        } else {
            "0 included inline comments".to_string()
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Verdict"),
                    )
                    .child(verdict_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child("Overall summary"),
                    )
                    .child(self.gf_review_summary_input.clone()),
            )
            .child(
                div()
                    .p(px(10.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(summary_line),
                    )
                    .when(out_of_diff_included > 0, |el| {
                        el.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(11.5))
                                .text_color(crate::theme::status_ink_for_hex(0xfbbf24, p))
                                .child(icon(
                                    IconName::AlertTriangle,
                                    crate::theme::status_ink_for_hex(0xfbbf24, p),
                                    px(13.0),
                                ))
                                .child(format!(
                                    "{out_of_diff_included} comment{} outside the current diff will be folded into the overall review summary.",
                                    if out_of_diff_included == 1 {
                                        " is"
                                    } else {
                                        "s are"
                                    }
                                )),
                        )
                    })
                    .when(gf.is_draft_stale(), |el| {
                        el.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                                .child(
                                    "Note: PR head changed since this draft was saved. Comments will be validated against the latest diff on submit.",
                                ),
                        )
                    }),
            );

        if let Some(err) = &modal.error {
            body = body.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .text_size(px(12.0))
                    .text_color(p.status_negative_ink)
                    .child(err.clone()),
            );
        }

        let submit_disabled = modal.busy || gf.can_submit_review().is_err();
        let mut submit_btn = div()
            .id("gf-submit-review-confirm")
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .bg(if submit_disabled {
                p.bg_card
            } else {
                p.btn_primary_bg
            })
            .border_1()
            .border_color(if submit_disabled {
                p.border_hairline
            } else {
                p.btn_primary_bg
            })
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(if submit_disabled {
                p.text_muted
            } else {
                p.btn_primary_ink
            })
            .child(if modal.busy {
                "Submitting..."
            } else {
                "Submit Review"
            });
        if !submit_disabled {
            submit_btn = submit_btn
                .cursor_pointer()
                .hover(|s| s.bg(p.btn_primary_hover))
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.confirm_gitforge_submit_review(cx);
                }));
        }

        div()
            .id("gitforge-submit-review-modal-dialog")
            .w(px(520.0))
            .max_w_full()
            .max_h(px(600.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_strong)
            .bg(p.bg_raised)
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .px(px(18.0))
                    .py(px(14.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .text_size(px(14.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(icon(IconName::CheckCircle, p.accent_primary, px(16.0)))
                                    .child("Finish Review"),
                            )
                            .when(!subtitle.is_empty(), |el| {
                                el.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(p.text_muted)
                                        .truncate()
                                        .child(subtitle),
                                )
                            }),
                    )
                    .child(
                        ui_kit::icon_button(
                            "gf-submit-review-close",
                            IconName::X,
                            px(24.0),
                            px(13.0),
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _e, window, cx| {
                            this.close_active_modal(window, cx);
                        })),
                    ),
            )
            .child(
                div()
                    .id("gf-submit-review-modal-body")
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .p(px(18.0))
                    .child(body),
            )
            .child(
                div()
                    .px(px(18.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("gf-submit-review-cancel")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(7.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_card)
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("Cancel")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.close_active_modal(window, cx);
                            })),
                    )
                    .child(submit_btn),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::acp::AgentModelInfo;
    use agent_desk_core::gitforge::{
        PRDraftComment, PRDraftCommentSource, PRDraftSeverity, ReviewLineSide,
    };
    use agent_desk_core::models::WorkspaceSnapshot;

    fn sample_summary(head_sha: &str) -> PullRequestSummary {
        PullRequestSummary {
            id: "repo-1#42".to_string(),
            watched_repo_id: "repo-1".to_string(),
            account_id: "acc-1".to_string(),
            provider: GitProvider::Github,
            repo_full_name: "acme/app".to_string(),
            number: 42,
            title: "Add PR review".to_string(),
            state: "open".to_string(),
            head_sha: head_sha.to_string(),
            ..Default::default()
        }
    }

    fn sample_comment(
        id: &str,
        source: PRDraftCommentSource,
        included: bool,
        out_of_diff: bool,
    ) -> PRDraftComment {
        PRDraftComment {
            id: id.to_string(),
            file_path: "src/lib.rs".to_string(),
            old_path: String::new(),
            line: 12,
            side: ReviewLineSide::New,
            body: format!("comment {id}"),
            source,
            severity: PRDraftSeverity::Warning,
            included,
            out_of_diff,
            created_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn should_reload_detail_only_on_new_completed_agent_review() {
        let running = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Running,
                ..Default::default()
            }),
            ..Default::default()
        };
        let completed_1 = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Completed,
                finished_at: Some(100),
                ..Default::default()
            }),
            ..Default::default()
        };
        let completed_2 = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-2".to_string(),
                status: PRAgentReviewStatus::Completed,
                finished_at: Some(200),
                ..Default::default()
            }),
            ..Default::default()
        };
        let failed = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Failed,
                ..Default::default()
            }),
            ..Default::default()
        };
        let completed_no_id_1 = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                status: PRAgentReviewStatus::Completed,
                finished_at: Some(100),
                ..Default::default()
            }),
            ..Default::default()
        };
        let completed_no_id_2 = PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                status: PRAgentReviewStatus::Completed,
                finished_at: Some(200),
                ..Default::default()
            }),
            ..Default::default()
        };

        assert!(!should_reload_detail_after_draft_refresh(None, None));
        assert!(!should_reload_detail_after_draft_refresh(
            None,
            Some(&running)
        ));
        assert!(!should_reload_detail_after_draft_refresh(
            Some(&running),
            Some(&failed)
        ));
        assert!(should_reload_detail_after_draft_refresh(
            None,
            Some(&completed_1)
        ));
        assert!(should_reload_detail_after_draft_refresh(
            Some(&running),
            Some(&completed_1)
        ));
        assert!(!should_reload_detail_after_draft_refresh(
            Some(&completed_1),
            Some(&completed_1)
        ));
        assert!(should_reload_detail_after_draft_refresh(
            Some(&completed_1),
            Some(&completed_2)
        ));
        assert!(!should_reload_detail_after_draft_refresh(
            Some(&completed_no_id_1),
            Some(&completed_no_id_1)
        ));
        assert!(should_reload_detail_after_draft_refresh(
            Some(&completed_no_id_1),
            Some(&completed_no_id_2)
        ));
    }

    #[test]
    fn format_review_draft_chip_and_short_sha() {
        assert_eq!(
            format_review_draft_chip(0, 0, 0, 0),
            "Draft: 0 · Human 0 · Agent 0"
        );
        assert_eq!(
            format_review_draft_chip(3, 3, 1, 2),
            "Draft: 3 · Human 1 · Agent 2"
        );
        assert_eq!(
            format_review_draft_chip(5, 3, 2, 3),
            "Draft: 5 (3 included) · Human 2 · Agent 3"
        );
        assert_eq!(short_commit_sha("  abcdef1234567890  "), "abcdef1");
        assert_eq!(short_commit_sha("abc"), "abc");
    }

    #[test]
    fn build_agent_review_status_view_maps_all_statuses_and_badges() {
        let running = PRAgentReviewRun {
            run_id: "r1".to_string(),
            status: PRAgentReviewStatus::Running,
            agent_type: AgentType::Codex,
            context_mode: PRAgentReviewContextMode::Worktree,
            session_id: "  sess-1  ".to_string(),
            error: "ignored while running".to_string(),
            ..Default::default()
        };
        let rv = build_agent_review_status_view(&running);
        assert_eq!(rv.label, "Codex reviewing...");
        assert_eq!(rv.color_hex, 0xf59e0b);
        assert_eq!(rv.context_badge, "worktree");
        assert!(rv.can_cancel);
        assert_eq!(rv.session_id.as_deref(), Some("sess-1"));
        assert!(rv.error_text.is_none());

        let failed = PRAgentReviewRun {
            status: PRAgentReviewStatus::Failed,
            agent_type: AgentType::OpenCode,
            context_mode: PRAgentReviewContextMode::DiffOnly,
            session_id: "   ".to_string(),
            error: "  timed out  ".to_string(),
            ..Default::default()
        };
        let fv = build_agent_review_status_view(&failed);
        assert_eq!(fv.label, "OpenCode review failed");
        assert_eq!(fv.color_hex, 0xef4444);
        assert_eq!(fv.context_badge, "diff_only");
        assert!(!fv.can_cancel);
        assert!(fv.session_id.is_none());
        assert_eq!(fv.error_text.as_deref(), Some("timed out"));

        let completed = PRAgentReviewRun {
            status: PRAgentReviewStatus::Completed,
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let cv = build_agent_review_status_view(&completed);
        assert_eq!(cv.label, "Antigravity review complete");
        assert_eq!(cv.color_hex, 0x22c55e);
        assert!(!cv.can_cancel);

        let cancelled = PRAgentReviewRun {
            status: PRAgentReviewStatus::Cancelled,
            agent_type: AgentType::Devin,
            ..Default::default()
        };
        let xv = build_agent_review_status_view(&cancelled);
        assert_eq!(xv.label, "Devin review cancelled");
        assert_eq!(xv.color_hex, 0x71717a);
        assert!(!xv.can_cancel);
    }

    #[test]
    fn resolve_defaults_and_validate_agent_review_request() {
        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        state.coding_agent_settings.default_agent = AgentType::Codex;
        state
            .coding_agent_settings
            .default_models
            .insert(AgentType::Codex.as_str().to_string(), "gpt-5-codex".into());
        state.models_catalog.set_models_for(
            &AgentType::Codex,
            vec![
                AgentModelInfo {
                    id: "gpt-5-codex".into(),
                    name: "GPT-5 Codex".into(),
                    ..Default::default()
                },
                AgentModelInfo {
                    id: "o4-mini".into(),
                    name: "o4-mini".into(),
                    ..Default::default()
                },
            ],
            None,
            None,
        );

        let (def_agent, def_model) = resolve_pr_agent_review_defaults(&state);
        assert_eq!(def_agent.as_deref(), Some("codex"));
        assert_eq!(def_model.as_deref(), Some("gpt-5-codex"));

        state.gitforge.open_agent_review_modal(def_agent, def_model);
        let req = validate_and_build_pr_agent_review_request(&state).unwrap();
        assert_eq!(req.agent_type.as_deref(), Some("codex"));
        assert_eq!(req.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(req.focus_preset, ReviewFocusPreset::BugsAndSecurity);
        assert!(req.extra_instructions.is_none());

        // Unavailable model is rejected.
        state
            .gitforge
            .agent_review_modal
            .as_mut()
            .unwrap()
            .set_model(Some("nonexistent-model".into()));
        assert!(
            validate_and_build_pr_agent_review_request(&state)
                .unwrap_err()
                .contains("not available")
        );

        // Disabled agent is rejected.
        state
            .coding_agent_settings
            .disabled_agents
            .push(AgentType::OpenCode);
        state
            .gitforge
            .agent_review_modal
            .as_mut()
            .unwrap()
            .set_agent(Some("opencode".into()));
        assert!(
            validate_and_build_pr_agent_review_request(&state)
                .unwrap_err()
                .contains("disabled")
        );

        // Custom preset requires instructions.
        state
            .gitforge
            .agent_review_modal
            .as_mut()
            .unwrap()
            .set_agent(Some("codex".into()));
        state
            .gitforge
            .agent_review_modal
            .as_mut()
            .unwrap()
            .set_focus_preset(ReviewFocusPreset::Custom);
        assert!(validate_and_build_pr_agent_review_request(&state).is_err());

        state
            .gitforge
            .agent_review_modal
            .as_mut()
            .unwrap()
            .set_extra_instructions("  Check concurrency  ");
        let custom_req = validate_and_build_pr_agent_review_request(&state).unwrap();
        assert_eq!(custom_req.focus_preset, ReviewFocusPreset::Custom);
        assert_eq!(
            custom_req.extra_instructions.as_deref(),
            Some("Check concurrency")
        );
    }

    #[test]
    fn build_submission_input_uses_included_comments_folds_out_of_diff_and_clears_draft() {
        let mut gf = GitForgeUiState {
            detail: Some(PullRequestDetail {
                summary: sample_summary("head-latest"),
                ..Default::default()
            }),
            review_draft: Some(PRReviewDraft {
                head_sha: "head-old".to_string(),
                verdict: PRReviewVerdict::Comment,
                overall_body: "old summary".to_string(),
                comments: vec![
                    sample_comment("h1", PRDraftCommentSource::Human, true, false),
                    sample_comment("a1", PRDraftCommentSource::Agent, true, true),
                    sample_comment("h2", PRDraftCommentSource::Human, false, false),
                ],
                ..Default::default()
            }),
            ..Default::default()
        };

        gf.open_submit_review_modal();
        gf.submit_review_modal
            .as_mut()
            .unwrap()
            .set_verdict(PRReviewVerdict::RequestChanges);
        gf.submit_review_modal
            .as_mut()
            .unwrap()
            .set_overall_body("Please fix these.");

        let input = build_gitforge_review_submission_input(&gf).unwrap();
        assert_eq!(input.action, "request_changes");
        assert!(input.clear_draft);
        assert_eq!(input.commit_sha.as_deref(), Some("head-latest"));
        assert_eq!(input.comments.len(), 1);
        assert_eq!(input.comments[0].id, "h1");
        assert!(input.body.contains("Please fix these."));
        assert!(input.body.contains("comment a1"));
        assert!(!input.body.contains("comment h2"));

        // Approve without a draft works with clear_draft = true.
        let mut empty_gf = GitForgeUiState {
            detail: Some(PullRequestDetail {
                summary: sample_summary("head-abc"),
                ..Default::default()
            }),
            ..Default::default()
        };
        empty_gf.open_submit_review_modal();
        empty_gf
            .submit_review_modal
            .as_mut()
            .unwrap()
            .set_verdict(PRReviewVerdict::Approve);
        let approve_input = build_gitforge_review_submission_input(&empty_gf).unwrap();
        assert_eq!(approve_input.action, "approve");
        assert!(approve_input.clear_draft);
        assert!(approve_input.comments.is_empty());
        assert_eq!(approve_input.commit_sha.as_deref(), Some("head-abc"));
    }

    #[test]
    fn format_review_submit_outcome_handles_clean_and_partial_failures() {
        let (clean_notice, clean_warn) = format_review_submit_outcome(
            PRReviewVerdict::Approve,
            GitProvider::Github,
            42,
            &PRReviewSubmitResult {
                ok: true,
                submitted_comment_ids: vec!["c1".into(), "c2".into()],
                folded_out_of_diff_count: 1,
                ..Default::default()
            },
        );
        assert!(clean_warn.is_none());
        assert_eq!(
            clean_notice.as_deref(),
            Some("Approved on #42 (2 inline comments, 1 folded into summary).")
        );

        let (partial_notice, partial_warn) = format_review_submit_outcome(
            PRReviewVerdict::RequestChanges,
            GitProvider::Gitlab,
            7,
            &PRReviewSubmitResult {
                ok: false,
                submitted_comment_ids: vec!["c1".into()],
                failed_comment_ids: vec!["c2".into()],
                warning: "1 comment failed: invalid line".into(),
                ..Default::default()
            },
        );
        assert_eq!(
            partial_notice.as_deref(),
            Some("Requested changes on !7 with warnings (1 posted, 1 failed).")
        );
        assert_eq!(
            partial_warn.as_deref(),
            Some("1 comment failed: invalid line")
        );

        let (fallback_notice, fallback_warn) = format_review_submit_outcome(
            PRReviewVerdict::Comment,
            GitProvider::Github,
            9,
            &PRReviewSubmitResult {
                ok: true,
                failed_comment_ids: vec!["c1".into(), "c2".into()],
                ..Default::default()
            },
        );
        assert_eq!(
            fallback_notice.as_deref(),
            Some("Submitted review on #9 with warnings (0 posted, 2 failed).")
        );
        assert_eq!(
            fallback_warn.as_deref(),
            Some("2 inline comments failed to submit and were kept in your draft.")
        );
    }

    #[test]
    fn diff_line_anchor_and_anchors_cover_add_del_context_lines() {
        let add = DiffLine {
            line_type: DiffLineType::Add,
            old_line: 0,
            new_line: 12,
            content: "let x = 1;".to_string(),
        };
        assert_eq!(diff_line_anchor(&add), Some((12, ReviewLineSide::New)));
        assert_eq!(diff_line_anchors(&add), vec![(12, ReviewLineSide::New)]);

        let del = DiffLine {
            line_type: DiffLineType::Del,
            old_line: 7,
            new_line: 0,
            content: "let old = 0;".to_string(),
        };
        assert_eq!(diff_line_anchor(&del), Some((7, ReviewLineSide::Old)));
        assert_eq!(diff_line_anchors(&del), vec![(7, ReviewLineSide::Old)]);

        let ctx = DiffLine {
            line_type: DiffLineType::Context,
            old_line: 5,
            new_line: 9,
            content: "fn main() {}".to_string(),
        };
        assert_eq!(diff_line_anchor(&ctx), Some((9, ReviewLineSide::New)));
        assert_eq!(
            diff_line_anchors(&ctx),
            vec![(9, ReviewLineSide::New), (5, ReviewLineSide::Old)]
        );
    }

    #[test]
    fn file_review_badges_and_thread_resolve_target_helpers() {
        assert_eq!(format_file_thread_badge(0, 0), None);
        assert_eq!(format_file_thread_badge(1, 0).as_deref(), Some("1 thread"));
        assert_eq!(
            format_file_thread_badge(2, 1).as_deref(),
            Some("3 threads (2 open)")
        );
        assert_eq!(
            format_file_thread_badge(0, 2).as_deref(),
            Some("2 resolved")
        );
        assert_eq!(format_file_draft_badge(0), None);
        assert_eq!(format_file_draft_badge(1).as_deref(), Some("1 draft"));
        assert_eq!(format_file_draft_badge(4).as_deref(), Some("4 drafts"));

        let mut thread = PullRequestReviewThread {
            id: "101".to_string(),
            graphql_id: None,
            ..Default::default()
        };
        assert_eq!(thread_resolve_target_id(&thread), "101");
        thread.graphql_id = Some("PRRT_xyz".to_string());
        assert_eq!(thread_resolve_target_id(&thread), "PRRT_xyz");

        let composer = GitForgeInlineComposerState {
            file_path: "./src/main.rs".to_string(),
            old_path: String::new(),
            line: 14,
            side: ReviewLineSide::New,
            editing_comment_id: None,
            body_draft: "nit".to_string(),
        };
        assert!(is_inline_composer_anchored_to(
            &composer,
            "src/main.rs",
            14,
            ReviewLineSide::New
        ));
        assert!(!is_inline_composer_anchored_to(
            &composer,
            "src/main.rs",
            14,
            ReviewLineSide::Old
        ));
    }
}
