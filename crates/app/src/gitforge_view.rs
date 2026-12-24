use std::process::{Command, Stdio};

use agent_desk_core::gitdiff::DiffLineType;
use agent_desk_core::gitforge::{
    CreateRemoteRepoInput, GitAccountPublic, GitProvider, PRCherryPickInput, PRMergeInput,
    PRReviewInput, PullRequestDetail, PullRequestSummary, redact_token,
};
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb};

use crate::gitforge_state::{
    GitForgeAccountsTab, GitForgeDetailTab, GitForgePrStateFilter, GitForgeReviewMode,
    can_quick_merge_pr, parse_cli_token_args, pr_number_prefix,
};
use crate::state::{ActiveModal, ChatViewMode};
use crate::view::{AgentDeskView, rgb_alpha};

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
        "success" => (0x22c55e, "CI đạt"),
        "failed" => (0xef4444, "CI lỗi"),
        "pending" => (0xf59e0b, "CI chạy"),
        "neutral" => (0x71717a, "CI bỏ qua"),
        _ => (0x71717a, ""),
    }
}

fn state_badge_color(state: &str, draft: bool) -> (u32, &'static str) {
    if draft {
        return (0x71717a, "Draft");
    }
    match state.to_ascii_lowercase().as_str() {
        "open" => (0x22c55e, "Đang mở"),
        "merged" => (0xa855f7, "Đã merge"),
        "closed" => (0xef4444, "Đã đóng"),
        _ => (0x71717a, "Khác"),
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

    pub(crate) fn load_gitforge_prs(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.list_error =
                Some("Server nhúng chưa khởi động nên chưa tải được PR / MR.".to_string());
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
        self.state.gitforge.selected_pr = Some((repo_id.clone(), number));
        self.state.gitforge.detail_tab = GitForgeDetailTab::Overview;
        self.state.gitforge.expanded_file = None;
        self.state.gitforge.file_diffs.clear();
        self.state.gitforge.comment_draft.clear();
        self.gf_comment_input.update(cx, |input, cx| {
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
        self.state.gitforge.detail_loading = true;
        self.state.gitforge.detail_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.get_pr_detail(&repo_id, number) })
                .await;

            let _ = this.update(cx, |view, cx| {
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
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.gitforge.action_busy = false;
                match res {
                    Ok(()) => {
                        view.state
                            .gitforge
                            .approved_local
                            .insert((repo_id.clone(), number));
                        view.state.gitforge.notice = Some(format!(
                            "Đã Approve {}{number}.",
                            pr_number_prefix(provider)
                        ));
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
                        GitForgeReviewMode::RequestChanges => mgr.review_pr(
                            &rid,
                            number,
                            &PRReviewInput {
                                action: "request_changes".to_string(),
                                body,
                            },
                        ),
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
                            GitForgeReviewMode::Comment => "Đã gửi bình luận.".to_string(),
                            GitForgeReviewMode::RequestChanges => {
                                "Đã gửi yêu cầu chỉnh sửa.".to_string()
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
            dialog.error = Some("Server nhúng chưa sẵn sàng.".to_string());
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
                            format!("Đã merge {}{number}.", pr_number_prefix(provider))
                        } else {
                            format!(
                                "Đã merge {}{number} ({}).",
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
                d.error = Some("Server nhúng chưa sẵn sàng.".to_string());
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
            dialog.error = Some("Server nhúng chưa sẵn sàng.".to_string());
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
                                "Đã tạo Cherry-pick MR !{} vào {}.",
                                cp.merge_request_number, cp.target_branch
                            )
                        } else {
                            format!("Đã cherry-pick vào {}.", cp.target_branch)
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
                self.state.gitforge.modal_error = Some("Server nhúng chưa sẵn sàng.".to_string());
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
                                "Đã cập nhật {} (@{}).",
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
                Some("Vui lòng nhập Personal Access Token (PAT).".to_string());
            cx.notify();
            return;
        }
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.git_forge()) else {
            self.state.gitforge.modal_error = Some("Server nhúng chưa sẵn sàng.".to_string());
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
                            "Đã kết nối {} (@{}).",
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
                            "Kết nối hợp lệ: {} (@{}).",
                            acc.provider.display_name(),
                            acc.username
                        ));
                    }
                    Err(err) => {
                        view.state.gitforge.modal_error = Some(format!("Kiểm tra thất bại: {err}"));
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
                                "Chưa cài đặt '{bin}' CLI trên máy này. Hãy dán PAT thủ công."
                            )
                        })?;
                    if !output.status.success() {
                        return Err(format!(
                            "Không đọc được token từ '{bin} auth token'. Hãy đăng nhập CLI trước hoặc dán PAT thủ công."
                        ));
                    }
                    let tok = String::from_utf8_lossy(&output.stdout).trim().to_string();
                    if tok.is_empty() {
                        return Err(format!("'{bin}' trả về token rỗng."));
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
                            "Đã lấy token từ '{bin}' CLI. Bấm \"Kết nối tài khoản\" để lưu."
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
            self.state.gitforge.modal_error = Some("Vui lòng nhập tên repository.".to_string());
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
                            " và đã tự theo dõi PR/MR"
                        } else {
                            ""
                        };
                        view.state.gitforge.modal_notice =
                            Some(format!("Đã tạo repo {}{watch_note}.", repo.full_name));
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
                            Some("Đã xóa tài khoản Git và các repo theo dõi.".to_string());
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
                            Some(format!("Đã theo dõi {name_for_ui}."));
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

    /// Renders Column 3 when [`ChatViewMode::PullRequests`] is active.
    pub(crate) fn render_pull_requests_view(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;

        let header = div()
            .px(px(16.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("GitHub & GitLab PR / MR"),
                    )
                    .child(
                        div()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.149, p))
                            .text_size(px(11.0))
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child(format!("{} đang mở", gf.open_pr_count)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("gf-refresh-btn")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_hover)
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .child(if gf.list_loading {
                                "Đang tải..."
                            } else {
                                "Làm mới"
                            })
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.load_gitforge_prs(true, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("gf-accounts-btn")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.btn_primary_ink)
                            .cursor_pointer()
                            .child("Tài khoản & Repo")
                            .on_click(cx.listener(|this, _e, window, cx| {
                                this.open_gitforge_accounts_modal(
                                    GitForgeAccountsTab::Accounts,
                                    window,
                                    cx,
                                );
                            })),
                    ),
            );

        let mut filter_bar = div()
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));

        for tab in [
            GitForgePrStateFilter::Open,
            GitForgePrStateFilter::Merged,
            GitForgePrStateFilter::All,
        ] {
            let active = gf.state_filter == tab;
            filter_bar = filter_bar.child(
                div()
                    .id(SharedString::from(format!("gf-tab-{}", tab.as_api_str())))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(if active { p.btn_primary_bg } else { p.bg_hover })
                    .text_size(px(12.0))
                    .text_color(if active {
                        p.btn_primary_ink
                    } else {
                        p.text_secondary
                    })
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

        if !gf.watched_repos.is_empty() {
            let all_selected = gf.repo_filter_id.is_none();
            filter_bar = filter_bar.child(
                div()
                    .id("gf-repo-filter-all")
                    .ml(px(8.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(if all_selected {
                        p.focus_ring
                    } else {
                        p.border_strong
                    })
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .cursor_pointer()
                    .child("Tất cả repo")
                    .on_click(cx.listener(|this, _e, _w, cx| {
                        this.state.gitforge.repo_filter_id = None;
                        this.load_gitforge_prs(false, cx);
                    })),
            );
            for repo in &gf.watched_repos {
                let rid = repo.id.clone();
                let active = gf.repo_filter_id.as_deref() == Some(repo.id.as_str());
                filter_bar = filter_bar.child(
                    div()
                        .id(SharedString::from(format!("gf-repo-filter-{}", repo.id)))
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(if active {
                            p.focus_ring
                        } else {
                            p.border_strong
                        })
                        .bg(if active {
                            crate::theme::status_tint_for_hex(0x3b82f6, 0.133, p)
                        } else {
                            p.bg_raised
                        })
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .cursor_pointer()
                        .child(repo.full_name.clone())
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.state.gitforge.repo_filter_id = Some(rid.clone());
                            this.load_gitforge_prs(false, cx);
                        })),
                );
            }
        }

        let mut root = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(header)
            .child(filter_bar);

        if let Some(notice) = &gf.notice {
            root = root.child(
                div()
                    .mx(px(16.0))
                    .mt(px(8.0))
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
            root = root.child(
                div()
                    .mx(px(16.0))
                    .mt(px(8.0))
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

        if gf.accounts.is_empty() || gf.watched_repos.is_empty() {
            let msg = if gf.accounts.is_empty() {
                "Chưa kết nối tài khoản GitHub hoặc GitLab nào. Nhấn 'Tài khoản & Repo' để dán PAT và bắt đầu."
            } else {
                "Chưa chọn repository nào để theo dõi PR / MR. Nhấn 'Tài khoản & Repo' -> tab Repo theo dõi để thêm."
            };
            return root.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(12.0))
                    .p(px(24.0))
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
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.btn_primary_ink)
                            .cursor_pointer()
                            .child("Cấu hình Tài khoản & Repo")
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

        // Main 2-pane split: PR/MR list on the left, selected PR detail on the right
        let list_pane = self.render_gitforge_list_pane(cx);
        let detail_pane = self.render_gitforge_detail_pane(cx);

        root.child(
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_row()
                .child(list_pane)
                .child(detail_pane),
        )
    }

    fn render_gitforge_list_pane(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let mut col = div()
            .id("gf-pr-list-scroll")
            .w(px(360.0))
            .flex_shrink_0()
            .h_full()
            .border_r_1()
            .border_color(p.border_hairline)
            .overflow_y_scroll()
            .p(px(10.0))
            .flex()
            .flex_col()
            .gap(px(8.0));

        if gf.prs.is_empty() {
            col = col.child(
                div()
                    .p(px(16.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(if gf.list_loading {
                        "Đang tải danh sách PR / MR..."
                    } else {
                        "Không có PR / MR nào khớp bộ lọc."
                    }),
            );
            return col;
        }

        for pr in &gf.prs {
            col = col.child(self.render_gitforge_pr_card(pr, cx));
        }
        col
    }

    fn render_gitforge_pr_card(&self, pr: &PullRequestSummary, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let selected = self.state.gitforge.selected_pr.as_ref()
            == Some(&(pr.watched_repo_id.clone(), pr.number));
        let (st_color, st_label) = state_badge_color(&pr.state, pr.draft);
        let (ci_color, ci_label) = ci_badge_color(&pr.ci_status);
        let prefix = pr_number_prefix(pr.provider);

        let rid = pr.watched_repo_id.clone();
        let num = pr.number;

        let mut header_meta = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.0))
            .child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(if pr.provider == GitProvider::Gitlab {
                        crate::theme::status_tint_for_hex(0xf97316, 0.149, p)
                    } else {
                        crate::theme::status_tint_for_hex(0x3b82f6, 0.149, p)
                    })
                    .text_size(px(10.0))
                    .text_color(if pr.provider == GitProvider::Gitlab {
                        crate::theme::status_ink_for_hex(0xfdba74, p)
                    } else {
                        crate::theme::status_ink_for_hex(0x93c5fd, p)
                    })
                    .child(pr.provider.display_name()),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!("{} {prefix}{num}", pr.repo_full_name)),
            )
            .child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb_alpha(st_color, 0x24))
                    .text_size(px(10.0))
                    .text_color(rgb(st_color))
                    .child(if pr.is_context_parent {
                        "Gốc (Đã merge)"
                    } else {
                        st_label
                    }),
            );

        if !ci_label.is_empty() {
            header_meta = header_meta.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb_alpha(ci_color, 0x24))
                    .text_size(px(10.0))
                    .text_color(rgb(ci_color))
                    .child(ci_label),
            );
        }

        let mut card = div()
            .rounded(px(8.0))
            .border_1()
            .border_color(if selected {
                p.focus_ring
            } else {
                p.border_hairline
            })
            .bg(if selected {
                crate::theme::status_tint_for_hex(0x18181f, 0.16, p)
            } else {
                p.bg_card
            })
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("gf-card-{}", pr.id)))
                    .p(px(10.0))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.select_gitforge_pr(rid.clone(), num, cx);
                    }))
                    .child(header_meta)
                    .child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(pr.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(format!(
                                "{} → {} · @{}",
                                pr.source_branch, pr.target_branch, pr.author
                            )),
                    ),
            );

        if !pr.is_context_parent {
            card = card.child(self.render_gitforge_quick_actions(pr, cx));
        }

        if !pr.cherry_picks.is_empty() {
            let mut children_box = div()
                .border_t_1()
                .border_color(p.border_hairline)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(4.0));
            for child in &pr.cherry_picks {
                let crid = child.watched_repo_id.clone();
                let cnum = child.number;
                let cprefix = pr_number_prefix(child.provider);
                let (cst_col, cst_lbl) = state_badge_color(&child.state, child.draft);
                children_box = children_box.child(
                    div()
                        .id(SharedString::from(format!("gf-child-{}", child.id)))
                        .px(px(6.0))
                        .py(px(4.0))
                        .rounded(px(5.0))
                        .bg(p.bg_raised)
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
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .child(format!(
                                    "↳ {} · {cprefix}{cnum} {}",
                                    child.target_branch, child.title
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(10.0))
                                .text_color(rgb(cst_col))
                                .child(cst_lbl),
                        ),
                );
            }
            card = card.child(children_box);
        }

        card
    }

    fn render_gitforge_quick_actions(
        &self,
        pr: &PullRequestSummary,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let is_open = pr.state.eq_ignore_ascii_case("open");
        let is_merged_gl =
            pr.provider == GitProvider::Gitlab && pr.state.eq_ignore_ascii_case("merged");
        let approved = self
            .state
            .gitforge
            .approved_local
            .contains(&(pr.watched_repo_id.clone(), pr.number));
        let merge_ok = can_quick_merge_pr(pr).is_ok();

        let mut row = div()
            .px(px(10.0))
            .py(px(6.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));

        if is_open {
            let rid = pr.watched_repo_id.clone();
            let num = pr.number;
            let prov = pr.provider;
            row = row.child(
                div()
                    .id(SharedString::from(format!("gf-approve-{}", pr.id)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .text_size(px(11.0))
                    .text_color(if approved {
                        crate::theme::status_ink_for_hex(0x86efac, p)
                    } else {
                        p.text_secondary
                    })
                    .cursor_pointer()
                    .child(if approved { "Đã duyệt" } else { "Approve" })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.approve_gitforge_pr(rid.clone(), num, prov, cx);
                    })),
            );

            let pr_for_merge = pr.clone();
            let mut merge_btn = div()
                .id(SharedString::from(format!("gf-merge-{}", pr.id)))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(if merge_ok {
                    p.btn_primary_bg
                } else {
                    p.bg_hover
                })
                .text_size(px(11.0))
                .text_color(if merge_ok {
                    p.btn_primary_ink
                } else {
                    p.text_muted
                })
                .child("Merge");
            if merge_ok {
                merge_btn = merge_btn.cursor_pointer().on_click(cx.listener(
                    move |this, _e, window, cx| {
                        this.open_gitforge_merge_modal(
                            pr_for_merge.clone(),
                            None,
                            None,
                            window,
                            cx,
                        );
                    },
                ));
            }
            row = row.child(merge_btn);
        }

        if is_merged_gl {
            let pr_for_cp = pr.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("gf-cp-{}", pr.id)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .text_size(px(11.0))
                    .text_color(p.text_secondary)
                    .cursor_pointer()
                    .child("Cherry-pick")
                    .on_click(cx.listener(move |this, _e, window, cx| {
                        this.open_gitforge_cherry_pick_modal(pr_for_cp.clone(), window, cx);
                    })),
            );
        }

        if is_safe_http_url(&pr.web_url) {
            let url = pr.web_url.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!("gf-ext-{}", pr.id)))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .cursor_pointer()
                    .child("Mở gốc")
                    .on_click(move |_e, _w, _cx| {
                        open_external_url_safe(&url);
                    }),
            );
        }

        row
    }

    fn render_gitforge_detail_pane(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let mut pane = div()
            .id("gf-detail-scroll")
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(12.0));

        if let Some(err) = &gf.detail_error {
            pane = pane.child(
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

        if gf.detail_loading && gf.detail.is_none() {
            return pane.child(
                div()
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child("Đang tải chi tiết PR / MR..."),
            );
        }

        let Some(detail) = gf.detail.as_ref() else {
            return pane.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child("Chọn một PR / MR bên trái để xem chi tiết, diff, duyệt và merge."),
            );
        };

        pane = pane.child(self.render_gitforge_detail_header(detail, cx));

        if detail.parent_pr.is_some()
            || !detail.summary.cherry_picks.is_empty()
            || !detail.sibling_cherry_picks.is_empty()
        {
            pane = pane.child(self.render_gitforge_lineage_card(detail, cx));
        }

        // Sub-tabs: Overview / Commits / Files
        let tabs = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(self.render_detail_tab_btn(
                "gf-dtab-overview",
                format!("Tổng quan & Bình luận ({})", detail.comments.len()),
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
                    "Diff ({} tệp, +{} / -{})",
                    detail.files.len(),
                    detail.total_additions,
                    detail.total_deletions
                ),
                GitForgeDetailTab::Files,
                cx,
            ));
        pane = pane.child(tabs);

        match gf.detail_tab {
            GitForgeDetailTab::Overview => {
                pane = pane.child(self.render_gitforge_overview_tab(detail, cx));
            }
            GitForgeDetailTab::Commits => {
                pane = pane.child(self.render_gitforge_commits_tab(detail));
            }
            GitForgeDetailTab::Files => {
                pane = pane.child(self.render_gitforge_files_tab(detail, cx));
            }
        }

        pane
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
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(6.0))
            .bg(if active {
                p.btn_primary_bg
            } else {
                p.bg_raised
            })
            .border_1()
            .border_color(if active {
                p.focus_ring
            } else {
                p.border_hairline
            })
            .text_size(px(12.0))
            .text_color(if active {
                p.btn_primary_ink
            } else {
                p.text_secondary
            })
            .cursor_pointer()
            .child(label)
            .on_click(cx.listener(move |this, _e, _w, cx| {
                this.state.gitforge.detail_tab = tab;
                cx.notify();
            }))
    }

    fn render_gitforge_detail_header(
        &self,
        detail: &PullRequestDetail,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let s = &detail.summary;
        let prefix = pr_number_prefix(s.provider);
        let (st_col, st_lbl) = state_badge_color(&s.state, s.draft);
        let (ci_col, ci_lbl) = ci_badge_color(&s.ci_status);
        let is_open = s.state.eq_ignore_ascii_case("open");
        let is_merged_gl =
            s.provider == GitProvider::Gitlab && s.state.eq_ignore_ascii_case("merged");

        let mut actions = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .mt(px(8.0));
        if is_open {
            let rid = s.watched_repo_id.clone();
            let num = s.number;
            let prov = s.provider;
            actions = actions.child(
                div()
                    .id("gf-detail-approve-btn")
                    .px(px(12.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_raised)
                    .text_size(px(12.0))
                    .text_color(if detail.approved_by_me {
                        crate::theme::status_ink_for_hex(0x86efac, p)
                    } else {
                        p.text_primary
                    })
                    .cursor_pointer()
                    .child(if detail.approved_by_me {
                        "Đã Approve"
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
                .font_weight(FontWeight::MEDIUM)
                .text_color(if can_merge {
                    p.btn_primary_ink
                } else {
                    p.text_muted
                })
                .child("Merge");
            if can_merge {
                mbtn = mbtn
                    .cursor_pointer()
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
                    .px(px(12.0))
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
        if is_safe_http_url(&s.web_url) {
            let url = s.web_url.clone();
            actions = actions.child(
                div()
                    .id("gf-detail-open-ext-btn")
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .cursor_pointer()
                    .child(format!("Mở trên {}", s.provider.display_name()))
                    .on_click(move |_e, _w, _cx| open_external_url_safe(&url)),
            );
        }

        let mut stats_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .mt(px(6.0))
            .child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb_alpha(st_col, 0x24))
                    .text_size(px(11.0))
                    .text_color(rgb(st_col))
                    .child(st_lbl),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!(
                        "Duyệt: {}{}",
                        detail.approved_count,
                        if detail.approved_by_me {
                            " (Bạn đã duyệt)"
                        } else {
                            ""
                        }
                    )),
            );
        if !ci_lbl.is_empty() {
            stats_row = stats_row.child(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(rgb_alpha(ci_col, 0x24))
                    .text_size(px(11.0))
                    .text_color(rgb(ci_col))
                    .child(ci_lbl),
            );
        }
        if !s.mergeable.is_empty() && s.mergeable != "unknown" {
            stats_row = stats_row.child(
                div()
                    .text_size(px(11.0))
                    .text_color(if s.mergeable == "conflicting" {
                        crate::theme::status_ink_for_hex(0xfca5a5, p)
                    } else {
                        p.text_muted
                    })
                    .child(format!("Trạng thái merge: {}", s.mergeable)),
            );
        }

        div()
            .p(px(14.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(format!(
                        "{} · {} {prefix}{}",
                        s.provider.display_name(),
                        s.repo_full_name,
                        s.number
                    )),
            )
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(s.title.clone()),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(format!(
                        "{} → {} · bởi @{}",
                        s.source_branch, s.target_branch, s.author
                    )),
            )
            .child(stats_row)
            .child(actions)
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
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child("Liên kết Cherry-pick"),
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
                    .rounded(px(6.0))
                    .bg(p.bg_raised)
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "Gốc: {pfx}{num} {} ({})",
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
                    .rounded(px(6.0))
                    .bg(p.bg_raised)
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
                    .rounded(px(6.0))
                    .bg(p.bg_raised)
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .text_color(p.text_secondary)
                    .child(format!(
                        "Cùng gốc → {} · {pfx}{num} {} ({})",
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
        let mut box_el = div().flex().flex_col().gap(px(10.0));

        if !detail.body.trim().is_empty() {
            box_el = box_el.child(
                div()
                    .p(px(12.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(12.5))
                    .text_color(p.text_secondary)
                    .child(detail.body.clone()),
            );
        }

        if !detail.checks.is_empty() {
            let mut checks_card = div()
                .p(px(12.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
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
                            .child(div().text_color(rgb(c)).child(format!("[{}]", chk.status)))
                            .child(div().text_color(p.text_secondary).child(
                                if chk.stage.is_empty() {
                                    chk.name.clone()
                                } else {
                                    format!("{} / {}", chk.stage, chk.name)
                                },
                            )),
                    );
            }
            box_el = box_el.child(checks_card);
        }

        // Comments timeline
        let mut comments_card = div()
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
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child(format!("Bình luận & Review ({})", detail.comments.len())),
            );
        if detail.comments.is_empty() {
            comments_card = comments_card.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Chưa có bình luận nào."),
            );
        } else {
            for c in &detail.comments {
                comments_card = comments_card.child(
                    div()
                        .p(px(8.0))
                        .rounded(px(6.0))
                        .bg(p.bg_raised)
                        .flex()
                        .flex_col()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_secondary)
                                .child(format!("@{} · {}", c.author, c.kind)),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_secondary)
                                .child(c.body.clone()),
                        ),
                );
            }
        }
        box_el = box_el.child(comments_card);

        // Comment / Request changes composer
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
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("gf-mode-comment")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(if mode == GitForgeReviewMode::Comment {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(11.0))
                            .text_color(if mode == GitForgeReviewMode::Comment {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child("Bình luận")
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.gitforge.review_mode = GitForgeReviewMode::Comment;
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id("gf-mode-req-changes")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(if mode == GitForgeReviewMode::RequestChanges {
                                p.status_negative
                            } else {
                                p.bg_hover
                            })
                            .text_size(px(11.0))
                            .text_color(if mode == GitForgeReviewMode::RequestChanges {
                                p.btn_primary_ink
                            } else {
                                p.text_secondary
                            })
                            .cursor_pointer()
                            .child("Yêu cầu chỉnh sửa")
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.gitforge.review_mode =
                                    GitForgeReviewMode::RequestChanges;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .p(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_session_detail)
                    .child(self.gf_comment_input.clone()),
            )
            .child(
                div().flex().child(
                    div()
                        .id("gf-send-comment-btn")
                        .px(px(12.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(if can_send {
                            p.btn_primary_bg
                        } else {
                            p.bg_hover
                        })
                        .text_size(px(12.0))
                        .text_color(if can_send {
                            p.btn_primary_ink
                        } else {
                            p.text_muted
                        })
                        .cursor_pointer()
                        .child(if mode == GitForgeReviewMode::RequestChanges {
                            "Gửi yêu cầu chỉnh sửa"
                        } else {
                            "Gửi bình luận"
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
        let mut list = div().flex().flex_col().gap(px(6.0));
        if detail.commits.is_empty() {
            return list.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Không có commit nào."),
            );
        }
        for c in &detail.commits {
            let first_line = c.message.lines().next().unwrap_or("").to_string();
            list = list.child(
                div()
                    .p(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(p.bg_hover)
                            .text_size(px(11.0))
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child(c.short_sha.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(p.text_primary)
                                    .child(first_line),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_muted)
                                    .child(c.author_name.clone()),
                            ),
                    ),
            );
        }
        list
    }

    fn render_gitforge_files_tab(&self, detail: &PullRequestDetail, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let gf = &self.state.gitforge;
        let mut list = div().flex().flex_col().gap(px(8.0));
        if detail.files.is_empty() {
            return list.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Không có tệp thay đổi."),
            );
        }

        for (idx, file) in detail.files.iter().enumerate() {
            let expanded = gf.expanded_file.as_deref() == Some(file.path.as_str());
            let path = file.path.clone();
            let mut card = div()
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(SharedString::from(format!("gf-diff-file-{idx}")))
                        .px(px(10.0))
                        .py(px(8.0))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.toggle_gitforge_diff_file(path.clone(), cx);
                        }))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(p.text_secondary)
                                .child(format!(
                                    "{} {}",
                                    if expanded { "▾" } else { "▸" },
                                    file.path
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(format!("+{} / -{}", file.additions, file.deletions)),
                        ),
                );

            if expanded {
                if gf.file_loading.as_deref() == Some(file.path.as_str()) {
                    card = card.child(
                        div()
                            .p(px(10.0))
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("Đang tải patch..."),
                    );
                } else if let Some(diff) = gf.file_diffs.get(&file.path) {
                    let mut body = div()
                        .border_t_1()
                        .border_color(p.border_hairline)
                        .p(px(8.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0));
                    if diff.is_binary {
                        body = body.child(
                            div()
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child("Tệp nhị phân."),
                        );
                    } else {
                        for hunk in &diff.hunks {
                            body = body.child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .bg(p.diff_hunk_bg)
                                    .font_family("Menlo")
                                    .text_size(px(11.0))
                                    .text_color(p.diff_hunk_ink)
                                    .child(hunk.header.clone()),
                            );
                            for line in &hunk.lines {
                                let (bg, fg, prefix) = match line.line_type {
                                    DiffLineType::Add => (p.diff_add_bg, p.diff_add_ink, "+"),
                                    DiffLineType::Del => (p.diff_del_bg, p.diff_del_ink, "-"),
                                    DiffLineType::Context => {
                                        (p.bg_session_detail, p.text_secondary, " ")
                                    }
                                };
                                body = body.child(
                                    div()
                                        .px(px(6.0))
                                        .bg(bg)
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .text_color(fg)
                                        .child(format!("{prefix}{}", line.content)),
                                );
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
                            .child("Tài khoản GitHub / GitLab & Repo theo dõi"),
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
                            .child("Đóng")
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
                            .child(format!("Tài khoản PAT ({})", gf.accounts.len()))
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
                            .child(format!("Repo theo dõi ({})", gf.watched_repos.len()))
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
                    .child(
                        div()
                            .p(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_session_detail)
                            .child(self.gf_account_label_input.clone()),
                    )
                    .child(
                        div()
                            .p(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_session_detail)
                            .child(self.gf_account_base_url_input.clone()),
                    )
                    .child(
                        div()
                            .p(px(6.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_session_detail)
                            .child(self.gf_account_token_input.clone()),
                    )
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
                                        "Đang xác thực..."
                                    } else if gf.editing_account_id.is_some() {
                                        "Cập nhật tài khoản"
                                    } else {
                                        "Kết nối tài khoản"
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
                                        "Đang đọc CLI..."
                                    } else if gf.new_account_provider == GitProvider::Github {
                                        "Lấy từ gh CLI"
                                    } else {
                                        "Lấy từ glab CLI"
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
                                        .child("Hủy sửa")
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
                                            .child(format!("Lỗi: {}", acc.last_error)),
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
                                        .child("Kiểm tra lại")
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
                                        .child("Sửa")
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
                                        .child("Xóa")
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
                            "Đóng form tạo repo"
                        } else {
                            "+ Tạo repo mới"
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
                            .child("Mặc định (Cá nhân)")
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
                                        "Tạo repository mới (đang tải namespace...)"
                                    } else {
                                        "Tạo repository mới"
                                    }),
                            )
                            .child(ns_row)
                            .child(
                                div()
                                    .p(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .bg(p.bg_session_detail)
                                    .child(self.gf_create_repo_name_input.clone()),
                            )
                            .child(
                                div()
                                    .p(px(6.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .bg(p.bg_session_detail)
                                    .child(self.gf_create_repo_desc_input.clone()),
                            )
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
                                                "✓ Tạo README"
                                            } else {
                                                "Tạo README"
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
                                                "✓ Tự theo dõi PR/MR"
                                            } else {
                                                "Tự theo dõi PR/MR"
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
                                                "Đang tạo..."
                                            } else {
                                                "Tạo repository"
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
                                                .child("Mở trên trình duyệt")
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
                                .p(px(6.0))
                                .rounded(px(6.0))
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(p.bg_session_detail)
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
                                    "Đang tải..."
                                } else {
                                    "Tìm repo"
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
                        format!(
                            "{}  [Có trên Mac: {}]",
                            cand.full_name, cand.local_project_name
                        )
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
                                    .child("Đang theo dõi")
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
                                    .child("+ Theo dõi")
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
                        .child("Repo đang theo dõi"),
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
                                    "[{}] {} ({} mở)",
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
                                                "Push: Bật"
                                            } else {
                                                "Push: Tắt"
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
                                            .child("Gỡ")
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
                        "Xác nhận Merge {pfx}{} · {}",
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
                    .child("Cảnh báo: CI / Pipeline đang lỗi!"),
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
                        "[{}] Xóa nhánh nguồn sau khi merge",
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

        body = body
            .child(
                div()
                    .p(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_session_detail)
                    .child(self.gf_merge_message_input.clone()),
            )
            .child(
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
                            .child("Hủy")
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
                                "Đang merge..."
                            } else {
                                "Xác nhận Merge"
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

        body = body.child(
            div()
                .p(px(6.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.bg_session_detail)
                .child(self.gf_branch_search_input.clone()),
        );

        let mut list = div().w_full().min_w_0().flex().flex_col().gap(px(4.0));
        if dialog.branches_loading {
            list = list.child(
                div()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("Đang tải nhánh..."),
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
                        "Nhánh gốc"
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
                        "[{}] Tạo Merge Request mới với thay đổi này",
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
                            .child("Hủy")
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
                                "Đang xử lý..."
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
}
