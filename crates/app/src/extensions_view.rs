use agent_desk_core::extensions::{
    CustomSubagent, ExtensionCLISyncEntry, ExtensionModelBinding, ExtensionModelMode,
    ExtensionScope, ExtensionSkillRecord, ExtensionSyncState, ExtensionSyncTargets,
    ImportExternalSubagentInput, MCPImportExternalInput, MCPImportJSONInput, MCPServerInput,
    MCPTestDraftInput, MCPTestResult, MCPTransport, SkillCreateInput, SkillDuplicateInput,
    SkillOverlayInput, SkillUpdateInput, SubagentInput,
};
use agent_desk_core::models::AgentType;
use gpui::{Context, Div, FontWeight, Rgba, SharedString, Stateful, div, prelude::*, px, rgb};

use crate::extensions_state::{
    ExtensionsModalKind, ExtensionsScopeFilter, ExtensionsTab, PendingExtensionDelete,
    format_model_binding_label,
};
use crate::icons::{IconName, icon};
use crate::state::ChatViewMode;
use crate::theme::ThemeTokens;
use crate::view::{AgentDeskView, rgb_alpha};

fn ext_tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn all_agents() -> [AgentType; 6] {
    [
        AgentType::Antigravity,
        AgentType::OpenCode,
        AgentType::Codex,
        AgentType::Cline,
        AgentType::Cursor,
        AgentType::Devin,
    ]
}

fn sync_badge_color(state: ExtensionSyncState) -> (u32, &'static str) {
    match state {
        ExtensionSyncState::Synced => (0x22c55e, "Synced"),
        ExtensionSyncState::Disabled => (0x71717a, "Disabled"),
        ExtensionSyncState::Unsupported => (0x71717a, "Unsupported"),
        ExtensionSyncState::Conflict => (0xf59e0b, "Conflict"),
        ExtensionSyncState::Error => (0xef4444, "Error"),
        ExtensionSyncState::AutoLoaded => (0x3b82f6, "Auto-loaded"),
    }
}

fn parse_args_text(raw: &str) -> Vec<String> {
    raw.split_whitespace().map(ToString::to_string).collect()
}

fn parse_skills_csv(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

impl AgentDeskView {
    pub(crate) fn sync_extensions_summary(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let summary = cx
                .background_executor()
                .spawn(async move { mgr.summary() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.apply_summary(summary);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn open_extensions_view(
        &mut self,
        tab: ExtensionsTab,
        rescan: bool,
        cx: &mut Context<Self>,
    ) {
        self.state.open_extensions(tab);
        self.reload_scripts_from_store();
        self.handle_voice_target_changed(cx);
        self.load_extensions_snapshot(rescan, cx);
        cx.notify();
    }

    pub(crate) fn load_extensions_snapshot(&mut self, rescan: bool, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        self.state.extensions.loading = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { if rescan { mgr.rescan() } else { mgr.snapshot() } })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.apply_snapshot(snap);
                if rescan {
                    view.reload_scripts_from_store();
                    view.state.extensions.notice =
                        Some("Rescanned Extensions & Skills.".to_string());
                    view.request_skills_discovery(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn ext_fallback_workspace(&self) -> String {
        self.state
            .snapshot
            .projects
            .first()
            .map(|p| p.path.clone())
            .unwrap_or_default()
    }

    fn sync_ext_modal_inputs(&mut self, cx: &mut Context<Self>) {
        let modal = self.state.extensions.active_modal.clone();
        let (name, title, desc, body, skills) = match modal {
            ExtensionsModalKind::SubagentEditor => {
                let d = &self.state.extensions.subagent_draft;
                (
                    d.handle.clone(),
                    d.name.clone(),
                    d.description.clone(),
                    d.instructions.clone(),
                    d.skill_names_csv.clone(),
                )
            }
            ExtensionsModalKind::SkillEditor => {
                let d = &self.state.extensions.skill_draft;
                (
                    d.slug.clone(),
                    String::new(),
                    d.description.clone(),
                    d.body.clone(),
                    d.model_binding.pinned_model.clone(),
                )
            }
            ExtensionsModalKind::SkillOverlayEditor => {
                let d = &self.state.extensions.skill_overlay_draft;
                (
                    d.slug.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                    d.model_binding.pinned_model.clone(),
                )
            }
            ExtensionsModalKind::SkillDuplicate => {
                let d = &self.state.extensions.skill_duplicate_draft;
                (
                    d.target_slug.clone(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                )
            }
            ExtensionsModalKind::McpEditor => {
                let d = &self.state.extensions.mcp_draft;
                let primary_target = if d.transport == MCPTransport::Stdio {
                    d.command.clone()
                } else {
                    d.url.clone()
                };
                (
                    d.name.clone(),
                    primary_target,
                    d.args_text.clone(),
                    d.description.clone(),
                    String::new(),
                )
            }
            ExtensionsModalKind::McpImportJson => {
                let d = &self.state.extensions.mcp_import_draft;
                (
                    String::new(),
                    String::new(),
                    String::new(),
                    d.raw.clone(),
                    String::new(),
                )
            }
            ExtensionsModalKind::None => return,
        };

        self.ext_name_input
            .update(cx, |i, cx| i.restore_text(name, cx));
        self.ext_title_input
            .update(cx, |i, cx| i.restore_text(title, cx));
        self.ext_desc_input
            .update(cx, |i, cx| i.restore_text(desc, cx));
        self.ext_body_input
            .update(cx, |i, cx| i.restore_text(body, cx));
        self.ext_skills_input
            .update(cx, |i, cx| i.restore_text(skills, cx));
        self.ext_kv_key_input
            .update(cx, |i, cx| i.restore_text(String::new(), cx));
        self.ext_kv_val_input
            .update(cx, |i, cx| i.restore_text(String::new(), cx));
    }

    fn save_ext_subagent(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.subagent_draft.clone();
        let input = SubagentInput {
            handle: d.handle,
            name: d.name,
            description: d.description,
            instructions: d.instructions,
            permission_mode: d.permission_mode,
            skill_names: parse_skills_csv(&d.skill_names_csv),
            model_binding: d.model_binding,
            scope: d.scope,
            project_id: String::new(),
            workspace_path: if d.scope == ExtensionScope::Project {
                d.workspace_path
            } else {
                String::new()
            },
            sync_targets: Some(d.sync_targets),
            force_adopt: false,
        };
        let editing_id = d.editing_id;
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(id) = editing_id {
                        mgr.update_subagent(&id, input)
                    } else {
                        mgr.create_subagent(input)
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(_) => {
                        view.state.extensions.close_modal();
                        view.state.extensions.notice = Some("Saved custom subagent.".to_string());
                        view.load_extensions_snapshot(false, cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn open_ext_edit_skill(&mut self, sk: ExtensionSkillRecord, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let path = sk.path.clone();
        self.state.extensions.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.read_skill_content(&path) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(content) => {
                        view.state.extensions.open_edit_skill(
                            &sk,
                            content.description,
                            content.body,
                        );
                        view.sync_ext_modal_inputs(cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ext_skill(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.skill_draft.clone();
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(path) = d.editing_path {
                        mgr.update_skill(SkillUpdateInput {
                            path,
                            description: d.description,
                            body: d.body,
                            model_binding: d.model_binding,
                            sync_targets: Some(d.sync_targets),
                        })
                    } else {
                        mgr.create_skill(SkillCreateInput {
                            slug: d.slug,
                            description: d.description,
                            body: d.body,
                            scope: d.scope,
                            project_id: String::new(),
                            workspace_path: if d.scope == ExtensionScope::Project {
                                d.workspace_path
                            } else {
                                String::new()
                            },
                            model_binding: d.model_binding,
                            sync_targets: Some(d.sync_targets),
                        })
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(_) => {
                        view.state.extensions.close_modal();
                        view.state.extensions.notice = Some("Saved skill.".to_string());
                        view.load_extensions_snapshot(false, cx);
                        view.request_skills_discovery(cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ext_skill_overlay(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.skill_overlay_draft.clone();
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.update_skill_overlay(SkillOverlayInput {
                        overlay_key: d.overlay_key,
                        scope: d.scope,
                        project_id: d.project_id,
                        workspace_path: d.workspace_path,
                        slug: d.slug,
                        model_binding: d.model_binding,
                        sync_targets: Some(d.sync_targets),
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(_) => {
                        view.state.extensions.close_modal();
                        view.state.extensions.notice =
                            Some("Updated model binding for skill.".to_string());
                        view.load_extensions_snapshot(false, cx);
                        view.request_skills_discovery(cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_ext_duplicate_skill(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.skill_duplicate_draft.clone();
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.duplicate_skill(SkillDuplicateInput {
                        source_path: d.source_path,
                        source_slug: d.source_slug,
                        target_slug: d.target_slug,
                        target_scope: d.target_scope,
                        target_project_id: String::new(),
                        target_workspace_path: if d.target_scope == ExtensionScope::Project {
                            d.target_workspace_path
                        } else {
                            String::new()
                        },
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(_) => {
                        view.state.extensions.close_modal();
                        view.state.extensions.notice = Some("Duplicated skill.".to_string());
                        view.load_extensions_snapshot(false, cx);
                        view.request_skills_discovery(cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn toggle_ext_skill_symlink(
        &mut self,
        sk: ExtensionSkillRecord,
        cli: AgentType,
        cx: &mut Context<Self>,
    ) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let mut next = sk.sync_targets;
        match cli {
            AgentType::Antigravity => next.antigravity = !next.antigravity,
            AgentType::OpenCode => next.opencode = !next.opencode,
            _ => return,
        }
        self.state.extensions.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.update_skill_overlay(SkillOverlayInput {
                        overlay_key: sk.overlay_key,
                        scope: sk.scope,
                        project_id: sk.project_id,
                        workspace_path: sk.workspace_path,
                        slug: sk.slug,
                        model_binding: sk.model_binding,
                        sync_targets: Some(next),
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                if let Err(err) = res {
                    view.state.extensions.error = Some(err.to_string());
                } else {
                    view.load_extensions_snapshot(false, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_ext_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.mcp_draft.clone();
        let input = MCPServerInput {
            name: d.name,
            description: d.description,
            transport: d.transport,
            command: if d.transport == MCPTransport::Stdio {
                d.command
            } else {
                String::new()
            },
            args: if d.transport == MCPTransport::Stdio {
                parse_args_text(&d.args_text)
            } else {
                Vec::new()
            },
            env_entries: if d.transport == MCPTransport::Stdio {
                d.env_rows.iter().map(|r| r.to_input()).collect()
            } else {
                Vec::new()
            },
            url: if d.transport == MCPTransport::Http {
                d.url
            } else {
                String::new()
            },
            header_entries: if d.transport == MCPTransport::Http {
                d.header_rows.iter().map(|r| r.to_input()).collect()
            } else {
                Vec::new()
            },
            scope: d.scope,
            project_id: String::new(),
            workspace_path: if d.scope == ExtensionScope::Project {
                d.workspace_path
            } else {
                String::new()
            },
            sync_targets: Some(d.sync_targets),
            force_adopt: false,
            force_adopt_cli: None,
            ..Default::default()
        };
        let editing_id = d.editing_id;
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(id) = editing_id {
                        mgr.update_mcp_server(&id, input)
                    } else {
                        mgr.create_mcp_server(input)
                    }
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(_) => {
                        view.state.extensions.close_modal();
                        view.state.extensions.notice = Some("Saved MCP server.".to_string());
                        view.load_extensions_snapshot(false, cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_ext_mcp_draft(&mut self, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.mcp_draft.clone();
        self.state.extensions.draft_testing = true;
        self.state.extensions.draft_test_result = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.test_mcp_draft(MCPTestDraftInput {
                        source_server_id: d.editing_id.unwrap_or_default(),
                        name: d.name,
                        transport: d.transport,
                        command: d.command,
                        args: parse_args_text(&d.args_text),
                        env_entries: d.env_rows.iter().map(|r| r.to_input()).collect(),
                        url: d.url,
                        header_entries: d.header_rows.iter().map(|r| r.to_input()).collect(),
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.draft_testing = false;
                match res {
                    Ok(r) => view.state.extensions.draft_test_result = Some(r),
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn test_ext_mcp_server(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        self.state.extensions.testing_mcp_ids.insert(id.clone());
        cx.notify();

        let id_bg = id.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { mgr.test_mcp(&id_bg) })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.testing_mcp_ids.remove(&id);
                match res {
                    Ok((probe, _)) => {
                        view.state
                            .extensions
                            .mcp_test_results
                            .insert(id.clone(), probe);
                        view.state.extensions.expanded_mcp_test_id = Some(id);
                        view.load_extensions_snapshot(false, cx);
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit_ext_import_json(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        let Some(mgr) = self.server_handle.as_ref().and_then(|h| h.extensions()) else {
            return;
        };
        let d = self.state.extensions.mcp_import_draft.clone();
        self.state.extensions.busy = true;
        self.state.extensions.error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    mgr.import_mcp_json(MCPImportJSONInput {
                        raw: d.raw,
                        json: String::new(),
                        scope: d.scope,
                        project_id: String::new(),
                        workspace_path: if d.scope == ExtensionScope::Project {
                            d.workspace_path
                        } else {
                            String::new()
                        },
                        sync_targets: None,
                        dry_run,
                        preview: dry_run,
                        force_adopt: false,
                    })
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.extensions.busy = false;
                match res {
                    Ok(out) => {
                        if dry_run {
                            view.state.extensions.mcp_import_draft.preview = out.preview;
                        } else {
                            let count = out.created.len();
                            view.state.extensions.close_modal();
                            view.state.extensions.notice =
                                Some(format!("Imported {count} MCP server(s)."));
                            view.load_extensions_snapshot(false, cx);
                        }
                    }
                    Err(err) => view.state.extensions.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_extensions_view(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ext = &self.state.extensions;
        let sub_count = ext
            .snapshot
            .as_ref()
            .map(|s| s.subagents.len())
            .unwrap_or(ext.summary.subagents.len());
        let skill_count = ext.snapshot.as_ref().map(|s| s.skills.len()).unwrap_or(0);
        let mcp_count = ext
            .snapshot
            .as_ref()
            .map(|s| s.mcp_servers.len())
            .unwrap_or(ext.summary.mcp_count);
        let scripts_count = self.state.scripts.scripts.len();

        let header =
            div()
                .w_full()
                .px(px(20.0))
                .py(px(12.0))
                .flex_shrink_0()
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .child(icon(IconName::Blocks, p.text_secondary, px(17.0)))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(
                                    div()
                                        .text_size(px(14.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child("Extensions"),
                                )
                                .child(div().text_size(px(11.5)).text_color(p.text_muted).child(
                                    "Custom Subagents, Skills, Model Bindings & MCP Servers",
                                )),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .id("ext-rescan-btn")
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(p.bg_hover))
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.load_extensions_snapshot(true, cx);
                                }))
                                .child(icon(IconName::RefreshCw, p.text_muted, px(13.0)))
                                .child(if ext.loading { "Scanning..." } else { "Rescan" }),
                        )
                        .child(
                            div()
                                .id("ext-back-btn")
                                .px(px(9.0))
                                .py(px(5.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(p.bg_hover))
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_muted)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.state.set_chat_view_mode(ChatViewMode::Chat);
                                    cx.notify();
                                }))
                                .child(icon(IconName::X, p.text_muted, px(13.0)))
                                .child("Close"),
                        ),
                );

        let mut tabs_row = div()
            .w_full()
            .px(px(20.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0));

        let mut tab_btns = div().flex().items_center().gap(px(20.0));
        for (idx, (t, label)) in [
            (ExtensionsTab::Subagents, format!("Subagents ({sub_count})")),
            (ExtensionsTab::Skills, format!("Skills ({skill_count})")),
            (ExtensionsTab::Mcp, format!("MCP ({mcp_count})")),
            (ExtensionsTab::Scripts, format!("Scripts ({scripts_count})")),
        ]
        .into_iter()
        .enumerate()
        {
            let active = ext.active_tab == t;
            tab_btns = tab_btns.child(
                div()
                    .id(("ext-tab", idx))
                    .py(px(11.0))
                    .border_b_2()
                    .border_color(if active {
                        p.focus_ring
                    } else {
                        rgb_alpha(0, 0)
                    })
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active { p.text_primary } else { p.text_muted })
                    .hover(|s| s.text_color(p.text_primary))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.state.extensions.active_tab = t;
                        this.state.extensions.pending_delete = None;
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let mut actions = div().flex().items_center().py(px(6.0)).gap(px(6.0));
        match ext.active_tab {
            ExtensionsTab::Scripts => {
                actions = actions.child(
                    div()
                        .id("ext-create-script-btn")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _e, window, cx| {
                            let target_ws = match &this.state.extensions.scope_filter {
                                ExtensionsScopeFilter::Project(ws) => Some(ws.clone()),
                                _ => None,
                            };
                            this.handle_scripts_begin_create_with_scope(target_ws, window, cx);
                        }))
                        .child("+ New Script"),
                );
            }
            ExtensionsTab::Subagents => {
                actions = actions.child(
                    div()
                        .id("ext-create-sub-btn")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            let ws = this.ext_fallback_workspace();
                            this.state.extensions.open_create_subagent(&ws);
                            this.sync_ext_modal_inputs(cx);
                            cx.notify();
                        }))
                        .child("+ New Subagent"),
                );
            }
            ExtensionsTab::Skills => {
                actions = actions.child(
                    div()
                        .id("ext-create-skill-btn")
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _e, _w, cx| {
                            let ws = this.ext_fallback_workspace();
                            this.state.extensions.open_create_skill(&ws);
                            this.sync_ext_modal_inputs(cx);
                            cx.notify();
                        }))
                        .child("+ New Skill"),
                );
            }
            ExtensionsTab::Mcp => {
                actions = actions
                    .child(
                        div()
                            .id("ext-import-mcp-json-btn")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(p.border_strong)
                            .bg(p.bg_raised)
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                let ws = this.ext_fallback_workspace();
                                this.state.extensions.open_mcp_import_json(&ws);
                                this.sync_ext_modal_inputs(cx);
                                cx.notify();
                            }))
                            .child("Import JSON"),
                    )
                    .child(
                        div()
                            .id("ext-create-mcp-btn")
                            .px(px(10.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .hover(|s| s.bg(p.btn_primary_hover))
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                let ws = this.ext_fallback_workspace();
                                this.state.extensions.open_create_mcp(&ws);
                                this.sync_ext_modal_inputs(cx);
                                cx.notify();
                            }))
                            .child("+ Add MCP"),
                    );
            }
        }
        tabs_row = tabs_row.child(tab_btns).child(actions);

        // Full-width search bar inside the main pane (scope/projects moved to vertical Column 1 sidebar).
        let search_box = div()
            .w_full()
            .max_w(px(420.0))
            .pl(px(9.0))
            .pr(px(4.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(icon(IconName::Search, p.text_muted, px(13.0)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.ext_search_input.clone()),
            );

        let toolbar = div()
            .w_full()
            .px(px(20.0))
            .py(px(8.0))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .child(search_box);

        let mut content = div()
            .id("ext-body-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .p(px(16.0))
            .flex()
            .flex_col()
            .gap(px(10.0));

        if let Some(err) = &ext.error {
            content = content.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xef4444, 0.333, p))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.086, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }
        if let Some(notice) = &ext.notice {
            content = content.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x22c55e, 0.267, p))
                    .bg(crate::theme::status_tint_for_hex(0x22c55e, 0.078, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x86efac, p))
                    .child(notice.clone()),
            );
        }

        match ext.active_tab {
            ExtensionsTab::Subagents => content = self.render_ext_subagents(content, cx),
            ExtensionsTab::Skills => content = self.render_ext_skills(content, cx),
            ExtensionsTab::Mcp => content = self.render_ext_mcp(content, cx),
            ExtensionsTab::Scripts => content = self.render_ext_scripts(content, cx),
        }

        let main_pane = div()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .child(tabs_row)
            .child(toolbar)
            .child(content);

        let mut body = div().flex_1().min_h(px(0.0)).w_full().flex().flex_row();
        if !ext.sidebar_collapsed {
            body = body.child(self.render_extensions_sidebar_pane(p, cx));
        }
        body = body.child(main_pane);

        div()
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }

    fn render_extensions_sidebar_pane(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let ext = &self.state.extensions;
        let is_all = ext.scope_filter == ExtensionsScopeFilter::All;
        let is_global = ext.scope_filter == ExtensionsScopeFilter::Global;

        let mut col = div()
            .id("ext-sidebar-scroll")
            .w(px(240.0))
            .flex_shrink_0()
            .h_full()
            .bg(p.bg_deep)
            .border_r_1()
            .border_color(p.border_hairline)
            .overflow_y_scroll()
            .px(px(6.0))
            .py(px(8.0))
            .flex()
            .flex_col()
            .child(crate::ui_kit::section_header(
                "ext-sidebar-section-scope",
                "Scope",
                false,
                None,
                None,
                p,
            ))
            .child(
                crate::ui_kit::sidebar_row(
                    "ext-sidebar-scope-all",
                    Some(crate::ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Layers,
                        accent: None,
                    }),
                    "All",
                    None,
                    is_all,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.state.extensions.scope_filter = ExtensionsScopeFilter::All;
                    cx.notify();
                })),
            )
            .child(
                crate::ui_kit::sidebar_row(
                    "ext-sidebar-scope-global",
                    Some(crate::ui_kit::SidebarRowLeading::Icon {
                        name: IconName::Globe,
                        accent: None,
                    }),
                    "Global",
                    None,
                    is_global,
                    None,
                    p,
                )
                .on_click(cx.listener(|this, _e, _w, cx| {
                    this.state.extensions.scope_filter = ExtensionsScopeFilter::Global;
                    cx.notify();
                })),
            );

        let projects: Vec<_> = self
            .state
            .snapshot
            .projects
            .iter()
            .filter(|proj| !proj.path.trim().is_empty())
            .collect();

        if !projects.is_empty() {
            col = col.child(div().mt(px(8.0)).child(crate::ui_kit::section_header(
                "ext-sidebar-section-projects",
                "Projects",
                false,
                Some(SharedString::from(projects.len().to_string())),
                None,
                p,
            )));
            for (idx, proj) in projects.into_iter().enumerate() {
                let p_path = proj.path.trim().to_string();
                let filter = ExtensionsScopeFilter::Project(p_path);
                let active = ext.scope_filter == filter;
                let icon_name = crate::sidebar_view::project_icon_name(
                    &self.state.project_appearance,
                    &proj.name,
                );
                let accent = crate::sidebar_view::project_color_name(
                    &self.state.project_appearance,
                    &proj.name,
                )
                .map(|c| crate::theme::label_color_tokens(c, self.state.theme.mode).dot);

                col = col.child(
                    crate::ui_kit::sidebar_row(
                        ("ext-sidebar-proj", idx),
                        Some(crate::ui_kit::SidebarRowLeading::Icon {
                            name: icon_name,
                            accent,
                        }),
                        proj.name.clone(),
                        None,
                        active,
                        None,
                        p,
                    )
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.state.extensions.scope_filter = filter.clone();
                        cx.notify();
                    })),
                );
            }
        }

        col
    }

    fn render_sync_badge(
        &self,
        prefix: &'static str,
        entry: &ExtensionCLISyncEntry,
        on_force: Option<(String, Option<AgentType>, bool)>,
        cx: &mut Context<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let (color, label) = sync_badge_color(entry.state);
        let mut badge = div()
            .px(px(8.0))
            .py(px(2.5))
            .rounded(px(999.0))
            .bg(rgb_alpha(color, 0x18))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(11.0))
            .text_color(rgb(color))
            .child(div().w(px(5.5)).h(px(5.5)).rounded_full().bg(rgb(color)))
            .child(format!("{prefix}: {label}"));
        if entry.state == ExtensionSyncState::Conflict
            && let Some((id, cli, is_sub)) = on_force
        {
            badge = badge.child(
                div()
                    .id(SharedString::from(format!("ext-force-{prefix}-{id}")))
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(crate::theme::status_tint_for_hex(0xf59e0b, 0.200, p))
                    .cursor_pointer()
                    .text_color(crate::theme::status_ink_for_hex(0xfde68a, p))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        let Some(mgr) = this.server_handle.as_ref().and_then(|h| h.extensions())
                        else {
                            return;
                        };
                        let id_bg = id.clone();
                        let cli_bg = cli.clone();
                        cx.spawn(async move |this, cx| {
                            let res = cx
                                .background_executor()
                                .spawn(async move {
                                    if is_sub {
                                        mgr.sync_subagent_by_id(&id_bg, true).map(|_| ())
                                    } else {
                                        mgr.sync_mcp_by_id(&id_bg, true, cli_bg).map(|_| ())
                                    }
                                })
                                .await;
                            let _ = this.update(cx, |view, cx| {
                                if let Err(err) = res {
                                    view.state.extensions.error = Some(err.to_string());
                                } else {
                                    view.load_extensions_snapshot(false, cx);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }))
                    .child("Overwrite"),
            );
        }
        badge
    }

    fn render_ext_subagents(
        &self,
        mut container: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let items: Vec<CustomSubagent> = self
            .state
            .extensions
            .filtered_subagents()
            .into_iter()
            .cloned()
            .collect();
        if items.is_empty() {
            container = container.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No custom subagents yet."),
            );
        }
        for sub in items {
            let sub_edit = sub.clone();
            let sub_del_id = sub.id.clone();
            container = container.child(
                div()
                    .w_full()
                    .p(px(14.0))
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
                            .items_center()
                            .justify_between()
                            .gap(px(10.0))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(8.0))
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .font_family("Menlo")
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text_primary)
                                            .child(format!("@{}", sub.handle)),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .text_color(p.text_secondary)
                                            .truncate()
                                            .child(sub.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .px(px(6.0))
                                            .py(px(1.5))
                                            .rounded(px(4.0))
                                            .bg(p.bg_raised)
                                            .text_size(px(10.5))
                                            .text_color(p.text_muted)
                                            .child(sub.scope.as_str()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .flex_shrink_0()
                                    .gap(px(4.0))
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ext-sub-edit-{}",
                                                sub.id
                                            )))
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .hover(|s| s.bg(p.bg_hover))
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(p.text_secondary)
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.state.extensions.open_edit_subagent(&sub_edit);
                                                this.sync_ext_modal_inputs(cx);
                                                cx.notify();
                                            }))
                                            .child("Edit"),
                                    )
                                    .child({
                                        let is_pending_del = self.state.extensions.pending_delete
                                            == Some(PendingExtensionDelete::Subagent(
                                                sub_del_id.clone(),
                                            ));
                                        if is_pending_del {
                                            let confirm_id = sub_del_id.clone();
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.0))
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "ext-sub-del-confirm-{}",
                                                            sub.id
                                                        )))
                                                        .px(px(8.0))
                                                        .py(px(4.0))
                                                        .rounded(px(6.0))
                                                        .bg(p.status_negative)
                                                        .cursor_pointer()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(p.btn_primary_ink)
                                                        .on_click(cx.listener(
                                                            move |this, _e, _w, cx| {
                                                                this.state
                                                                    .extensions
                                                                    .pending_delete = None;
                                                                let Some(mgr) = this
                                                                    .server_handle
                                                                    .as_ref()
                                                                    .and_then(|h| h.extensions())
                                                                else {
                                                                    return;
                                                                };
                                                                let id_bg = confirm_id.clone();
                                                                cx.spawn(async move |this, cx| {
                                                                    let res = cx
                                                                        .background_executor()
                                                                        .spawn(async move {
                                                                            mgr.delete_subagent(
                                                                                &id_bg,
                                                                            )
                                                                        })
                                                                        .await;
                                                                    let _ =
                                                                        this.update(cx, |view, cx| {
                                                                            if let Err(err) = res {
                                                                                view.state
                                                                                    .extensions
                                                                                    .error = Some(
                                                                                    err.to_string(),
                                                                                );
                                                                            } else {
                                                                                view.load_extensions_snapshot(false, cx);
                                                                            }
                                                                            cx.notify();
                                                                        });
                                                                })
                                                                .detach();
                                                            },
                                                        ))
                                                        .child("Confirm delete"),
                                                )
                                                .child(
                                                    div()
                                                        .id(SharedString::from(format!(
                                                            "ext-sub-del-cancel-{}",
                                                            sub.id
                                                        )))
                                                        .px(px(7.0))
                                                        .py(px(4.0))
                                                        .rounded(px(6.0))
                                                        .hover(|s| s.bg(p.bg_hover))
                                                        .cursor_pointer()
                                                        .text_xs()
                                                        .text_color(p.text_secondary)
                                                        .on_click(cx.listener(
                                                            |this, _e, _w, cx| {
                                                                this.state
                                                                    .extensions
                                                                    .pending_delete = None;
                                                                cx.notify();
                                                            },
                                                        ))
                                                        .child("Cancel"),
                                                )
                                                .into_any_element()
                                        } else {
                                            let arm_id = sub_del_id.clone();
                                            div()
                                                .id(SharedString::from(format!(
                                                    "ext-sub-del-{}",
                                                    sub.id
                                                )))
                                                .px(px(9.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .hover(|s| {
                                                    s.bg(p.status_negative_surface)
                                                        .text_color(p.status_negative_ink)
                                                })
                                                .cursor_pointer()
                                                .text_xs()
                                                .text_color(p.text_muted)
                                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                                    this.state.extensions.pending_delete = Some(
                                                        PendingExtensionDelete::Subagent(
                                                            arm_id.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                }))
                                                .child("Delete")
                                                .into_any_element()
                                        }
                                    }),
                            ),
                    )
                    .child(div().text_xs().text_color(p.text_muted).child(format!(
                        "Model: {}{}",
                        format_model_binding_label(&sub.model_binding),
                        if sub.permission_mode == "read_only" {
                            " · Read-only"
                        } else {
                            ""
                        }
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(self.render_sync_badge(
                                "AG",
                                &sub.sync_status.antigravity,
                                Some((sub.id.clone(), None, true)),
                                cx,
                            ))
                            .child(self.render_sync_badge(
                                "OC",
                                &sub.sync_status.opencode,
                                Some((sub.id.clone(), None, true)),
                                cx,
                            ))
                            .child(self.render_sync_badge(
                                "CX",
                                &sub.sync_status.codex,
                                Some((sub.id.clone(), None, true)),
                                cx,
                            )),
                    ),
            );
        }

        let externals: Vec<_> = self
            .state
            .extensions
            .filtered_external_subagents()
            .into_iter()
            .cloned()
            .collect();
        if !externals.is_empty() {
            container = container.child(
                div()
                    .pt(px(8.0))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(format!("External detected ({})", externals.len())),
            );
            for ext in externals {
                let ext_id = ext.id.clone();
                let ext_path = ext.source_path.clone();
                container = container.child(
                    div()
                        .w_full()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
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
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_secondary)
                                        .child(format!(
                                            "@{} · {}",
                                            ext.handle,
                                            ext.source_cli.display_name()
                                        )),
                                )
                                .child(
                                    div()
                                        .font_family("Menlo")
                                        .text_size(px(10.0))
                                        .text_color(p.text_muted)
                                        .child(ext.source_path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("ext-sub-imp-{}", ext.id)))
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(p.btn_primary_bg)
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    let Some(mgr) =
                                        this.server_handle.as_ref().and_then(|h| h.extensions())
                                    else {
                                        return;
                                    };
                                    let id_bg = ext_id.clone();
                                    let path_bg = ext_path.clone();
                                    cx.spawn(async move |this, cx| {
                                        let res = cx
                                            .background_executor()
                                            .spawn(async move {
                                                mgr.import_external_subagent(
                                                    ImportExternalSubagentInput {
                                                        id: id_bg,
                                                        source_path: path_bg,
                                                        ..Default::default()
                                                    },
                                                )
                                            })
                                            .await;
                                        let _ = this.update(cx, |view, cx| {
                                            if let Err(err) = res {
                                                view.state.extensions.error = Some(err.to_string());
                                            } else {
                                                view.load_extensions_snapshot(false, cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }))
                                .child("Import"),
                        ),
                );
            }
        }
        container
    }

    fn render_ext_skills(
        &self,
        mut container: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let items: Vec<ExtensionSkillRecord> = self
            .state
            .extensions
            .filtered_skills()
            .into_iter()
            .cloned()
            .collect();
        if items.is_empty() {
            return container.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No matching skills."),
            );
        }
        for (idx, sk) in items.into_iter().enumerate() {
            let sk_edit = sk.clone();
            let sk_ov = sk.clone();
            let sk_dup = sk.clone();
            let sk_del_path = sk.path.clone();
            let sk_ag = sk.clone();
            let sk_oc = sk.clone();

            let mut actions = div().flex().items_center().flex_shrink_0().gap(px(4.0));
            if sk.editable && !sk.path.is_empty() {
                actions = actions.child(
                    div()
                        .id(("ext-sk-edit", idx))
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            this.open_ext_edit_skill(sk_edit.clone(), cx);
                        }))
                        .child("Edit"),
                );
            }
            actions = actions.child(
                div()
                    .id(("ext-sk-model", idx))
                    .px(px(9.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.14, p))
                    .hover(|s| s.bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.22, p)))
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.state.extensions.open_skill_overlay(&sk_ov);
                        this.sync_ext_modal_inputs(cx);
                        cx.notify();
                    }))
                    .child("Model"),
            );
            if !sk.path.is_empty() {
                actions = actions.child(
                    div()
                        .id(("ext-sk-dup", idx))
                        .px(px(9.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            let ws = this.ext_fallback_workspace();
                            this.state.extensions.open_duplicate_skill(&sk_dup, &ws);
                            this.sync_ext_modal_inputs(cx);
                            cx.notify();
                        }))
                        .child("Duplicate"),
                );
            }
            if sk.editable && !sk.path.is_empty() {
                let is_pending_del = self.state.extensions.pending_delete
                    == Some(PendingExtensionDelete::Skill(sk_del_path.clone()));
                if is_pending_del {
                    let confirm_path = sk_del_path.clone();
                    actions = actions
                        .child(
                            div()
                                .id(("ext-sk-del-confirm", idx))
                                .px(px(8.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(p.status_negative)
                                .cursor_pointer()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.state.extensions.pending_delete = None;
                                    let Some(mgr) =
                                        this.server_handle.as_ref().and_then(|h| h.extensions())
                                    else {
                                        return;
                                    };
                                    let path_bg = confirm_path.clone();
                                    cx.spawn(async move |this, cx| {
                                        let res = cx
                                            .background_executor()
                                            .spawn(async move { mgr.delete_skill(&path_bg) })
                                            .await;
                                        let _ = this.update(cx, |view, cx| {
                                            if let Err(err) = res {
                                                view.state.extensions.error = Some(err.to_string());
                                            } else {
                                                view.load_extensions_snapshot(false, cx);
                                                view.request_skills_discovery(cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }))
                                .child("Confirm delete"),
                        )
                        .child(
                            div()
                                .id(("ext-sk-del-cancel", idx))
                                .px(px(7.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .hover(|s| s.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _e, _w, cx| {
                                    this.state.extensions.pending_delete = None;
                                    cx.notify();
                                }))
                                .child("Cancel"),
                        );
                } else {
                    let arm_path = sk_del_path.clone();
                    actions = actions.child(
                        div()
                            .id(("ext-sk-del", idx))
                            .px(px(9.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .hover(|s| {
                                s.bg(p.status_negative_surface)
                                    .text_color(p.status_negative_ink)
                            })
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.text_muted)
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                this.state.extensions.pending_delete =
                                    Some(PendingExtensionDelete::Skill(arm_path.clone()));
                                cx.notify();
                            }))
                            .child("Delete"),
                    );
                }
            }

            let model_label = format_model_binding_label(&sk.model_binding);
            let mut card = div()
                .w_full()
                .p(px(14.0))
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
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .font_family("Menlo")
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .truncate()
                                        .child(format!("/{}", sk.slug)),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(p.bg_raised)
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(format!("{:?}", sk.origin).to_lowercase()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(p.bg_raised)
                                        .text_size(px(10.5))
                                        .text_color(p.text_secondary)
                                        .child(model_label),
                                ),
                        )
                        .child(actions),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_muted)
                        .child(sk.description.clone()),
                );

            if sk.scope == ExtensionScope::Global && sk.editable {
                card = card.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(
                            div()
                                .id(("ext-sk-ag", idx))
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(if sk.sync_targets.antigravity {
                                    rgb_alpha(0x22c55e, 0x18)
                                } else {
                                    p.bg_raised
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(if sk.sync_targets.antigravity {
                                    rgb(0x22c55e)
                                } else {
                                    p.text_muted
                                })
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.toggle_ext_skill_symlink(
                                        sk_ag.clone(),
                                        AgentType::Antigravity,
                                        cx,
                                    );
                                }))
                                .child(div().w(px(5.5)).h(px(5.5)).rounded_full().bg(
                                    if sk.sync_targets.antigravity {
                                        rgb(0x22c55e)
                                    } else {
                                        p.text_muted
                                    },
                                ))
                                .child(format!(
                                    "AG symlink: {}",
                                    if sk.sync_targets.antigravity {
                                        "Enabled"
                                    } else {
                                        "Disabled"
                                    }
                                )),
                        )
                        .child(
                            div()
                                .id(("ext-sk-oc", idx))
                                .px(px(8.0))
                                .py(px(2.5))
                                .rounded(px(999.0))
                                .bg(if sk.sync_targets.opencode {
                                    rgb_alpha(0x22c55e, 0x18)
                                } else {
                                    p.bg_raised
                                })
                                .flex()
                                .items_center()
                                .gap(px(5.0))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .text_color(if sk.sync_targets.opencode {
                                    rgb(0x22c55e)
                                } else {
                                    p.text_muted
                                })
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.toggle_ext_skill_symlink(
                                        sk_oc.clone(),
                                        AgentType::OpenCode,
                                        cx,
                                    );
                                }))
                                .child(div().w(px(5.5)).h(px(5.5)).rounded_full().bg(
                                    if sk.sync_targets.opencode {
                                        rgb(0x22c55e)
                                    } else {
                                        p.text_muted
                                    },
                                ))
                                .child(format!(
                                    "OC symlink: {}",
                                    if sk.sync_targets.opencode {
                                        "Enabled"
                                    } else {
                                        "Disabled"
                                    }
                                )),
                        )
                        .child(self.render_sync_badge("Codex", &sk.sync_status.codex, None, cx)),
                );
            }
            container = container.child(card);
        }
        container
    }

    fn render_ext_mcp(
        &self,
        mut container: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let items: Vec<_> = self
            .state
            .extensions
            .filtered_mcp_servers()
            .into_iter()
            .cloned()
            .collect();
        if items.is_empty() {
            container = container.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("No MCP servers yet."),
            );
        }
        for srv in items {
            let srv_edit = srv.clone();
            let srv_test_id = srv.id.clone();
            let srv_del_id = srv.id.clone();
            let testing = self.state.extensions.testing_mcp_ids.contains(&srv.id);
            let live_probe = self.state.extensions.mcp_test_results.get(&srv.id).cloned();
            let expanded =
                self.state.extensions.expanded_mcp_test_id.as_deref() == Some(srv.id.as_str());

            let endpoint_text = if srv.transport == MCPTransport::Stdio {
                format!("{} {}", srv.command, srv.args.join(" "))
                    .trim()
                    .to_string()
            } else {
                srv.url.clone()
            };

            let mut card = div()
                .w_full()
                .p(px(14.0))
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
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_size(px(13.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(srv.name.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(p.bg_raised)
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(format!("{:?}", srv.transport).to_lowercase()),
                                )
                                .child(
                                    div()
                                        .px(px(6.0))
                                        .py(px(1.5))
                                        .rounded(px(4.0))
                                        .bg(p.bg_raised)
                                        .text_size(px(10.5))
                                        .text_color(p.text_muted)
                                        .child(srv.scope.as_str()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ext-mcp-test-{}", srv.id)))
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.14, p))
                                        .hover(|s| {
                                            s.bg(crate::theme::status_tint_for_hex(
                                                0x3b82f6, 0.22, p,
                                            ))
                                        })
                                        .cursor_pointer()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.test_ext_mcp_server(srv_test_id.clone(), cx);
                                        }))
                                        .child(if testing {
                                            "Testing..."
                                        } else {
                                            "Test"
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!("ext-mcp-edit-{}", srv.id)))
                                        .px(px(9.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .hover(|s| s.bg(p.bg_hover))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .on_click(cx.listener(move |this, _e, _w, cx| {
                                            this.state.extensions.open_edit_mcp(&srv_edit);
                                            this.sync_ext_modal_inputs(cx);
                                            cx.notify();
                                        }))
                                        .child("Edit"),
                                )
                                .child({
                                    let is_pending_del = self.state.extensions.pending_delete
                                        == Some(PendingExtensionDelete::Mcp(srv_del_id.clone()));
                                    if is_pending_del {
                                        let confirm_id = srv_del_id.clone();
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(4.0))
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "ext-mcp-del-confirm-{}",
                                                        srv.id
                                                    )))
                                                    .px(px(8.0))
                                                    .py(px(3.0))
                                                    .rounded(px(5.0))
                                                    .bg(p.status_negative)
                                                    .cursor_pointer()
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.btn_primary_ink)
                                                    .on_click(cx.listener(
                                                        move |this, _e, _w, cx| {
                                                            this.state.extensions.pending_delete =
                                                                None;
                                                            let Some(mgr) = this
                                                                .server_handle
                                                                .as_ref()
                                                                .and_then(|h| h.extensions())
                                                            else {
                                                                return;
                                                            };
                                                            let id_bg = confirm_id.clone();
                                                            cx.spawn(async move |this, cx| {
                                                                let res = cx
                                                                    .background_executor()
                                                                    .spawn(async move {
                                                                        mgr.delete_mcp_server(
                                                                            &id_bg,
                                                                        )
                                                                    })
                                                                    .await;
                                                                let _ = this.update(
                                                                    cx,
                                                                    |view, cx| {
                                                                        if let Err(err) = res {
                                                                            view.state
                                                                                .extensions
                                                                                .error = Some(
                                                                                err.to_string(),
                                                                            );
                                                                        } else {
                                                                            view.load_extensions_snapshot(false, cx);
                                                                        }
                                                                        cx.notify();
                                                                    },
                                                                );
                                                            })
                                                            .detach();
                                                        },
                                                    ))
                                                    .child("Confirm delete"),
                                            )
                                            .child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "ext-mcp-del-cancel-{}",
                                                        srv.id
                                                    )))
                                                    .px(px(6.0))
                                                    .py(px(3.0))
                                                    .rounded(px(5.0))
                                                    .border_1()
                                                    .border_color(p.border_strong)
                                                    .cursor_pointer()
                                                    .text_xs()
                                                    .text_color(p.text_secondary)
                                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                                        this.state.extensions.pending_delete = None;
                                                        cx.notify();
                                                    }))
                                                    .child("Cancel"),
                                            )
                                            .into_any_element()
                                    } else {
                                        let arm_id = srv_del_id.clone();
                                        div()
                                            .id(SharedString::from(format!(
                                                "ext-mcp-del-{}",
                                                srv.id
                                            )))
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(6.0))
                                            .hover(|s| {
                                                s.bg(p.status_negative_surface)
                                                    .text_color(p.status_negative_ink)
                                            })
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(p.text_muted)
                                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                                this.state.extensions.pending_delete = Some(
                                                    PendingExtensionDelete::Mcp(arm_id.clone()),
                                                );
                                                cx.notify();
                                            }))
                                            .child("Delete")
                                            .into_any_element()
                                    }
                                }),
                        ),
                )
                .child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(endpoint_text),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.0))
                        .child(self.render_sync_badge(
                            "AG",
                            &srv.sync_status.antigravity,
                            Some((srv.id.clone(), Some(AgentType::Antigravity), false)),
                            cx,
                        ))
                        .child(self.render_sync_badge(
                            "OC",
                            &srv.sync_status.opencode,
                            Some((srv.id.clone(), Some(AgentType::OpenCode), false)),
                            cx,
                        ))
                        .child(self.render_sync_badge(
                            "CX",
                            &srv.sync_status.codex,
                            Some((srv.id.clone(), Some(AgentType::Codex), false)),
                            cx,
                        )),
                );

            if expanded && let Some(probe) = live_probe {
                card = card.child(render_probe_result_panel(&probe, p));
            }
            container = container.child(card);
        }

        let externals: Vec<_> = self
            .state
            .extensions
            .filtered_external_mcp()
            .into_iter()
            .cloned()
            .collect();
        if !externals.is_empty() {
            container = container.child(
                div()
                    .pt(px(8.0))
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child(format!("External MCP detected ({})", externals.len())),
            );
            for ext in externals {
                let id_bg = ext.id.clone();
                let path_bg = ext.source_path.clone();
                let name_bg = ext.name.clone();
                container = container.child(
                    div()
                        .w_full()
                        .p(px(10.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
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
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_secondary)
                                        .child(format!(
                                            "{} · {}",
                                            ext.name,
                                            ext.source_cli.display_name()
                                        )),
                                )
                                .child(
                                    div()
                                        .font_family("Menlo")
                                        .text_size(px(10.0))
                                        .text_color(p.text_muted)
                                        .child(ext.source_path.clone()),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("ext-mcp-imp-{}", ext.id)))
                                .px(px(10.0))
                                .py(px(4.0))
                                .rounded(px(6.0))
                                .bg(p.btn_primary_bg)
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.btn_primary_ink)
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    let Some(mgr) =
                                        this.server_handle.as_ref().and_then(|h| h.extensions())
                                    else {
                                        return;
                                    };
                                    let id_c = id_bg.clone();
                                    let path_c = path_bg.clone();
                                    let name_c = name_bg.clone();
                                    cx.spawn(async move |this, cx| {
                                        let res = cx
                                            .background_executor()
                                            .spawn(async move {
                                                mgr.import_external_mcp(MCPImportExternalInput {
                                                    id: id_c,
                                                    source_path: path_c,
                                                    name: name_c,
                                                    ..Default::default()
                                                })
                                            })
                                            .await;
                                        let _ = this.update(cx, |view, cx| {
                                            if let Err(err) = res {
                                                view.state.extensions.error = Some(err.to_string());
                                            } else {
                                                view.load_extensions_snapshot(false, cx);
                                            }
                                            cx.notify();
                                        });
                                    })
                                    .detach();
                                }))
                                .child("Import"),
                        ),
                );
            }
        }
        container
    }

    fn render_ext_scripts(
        &self,
        mut container: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ext = &self.state.extensions;
        let scripts = self
            .state
            .scripts
            .filtered_scripts(&ext.scope_filter, &ext.search_query);
        let is_running = self.state.scripts.is_running;

        if let Some(err) = self.state.scripts.last_error.as_ref() {
            container = container.child(
                div()
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0xef4444, 0.267, p))
                    .bg(crate::theme::status_tint_for_hex(0xef4444, 0.086, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }

        if self.state.scripts.form_open {
            container = container.child(self.render_scripts_form_box(cx));
        }

        if scripts.is_empty() {
            container = container.child(
                div()
                    .p(px(16.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(if self.state.scripts.scripts.is_empty() {
                        "Chưa có script nào. Bấm “+ New Script” để thêm tác vụ nhanh 0-token."
                    } else {
                        "Không có script nào khớp bộ lọc hoặc từ khóa tìm kiếm hiện tại."
                    }),
            );
        } else {
            for def in scripts {
                let def_run = def.clone();
                let id_edit = def.id.clone();
                let id_del = def.id.clone();
                let id_del_confirm = def.id.clone();
                let pending_delete = matches!(
                    &ext.pending_delete,
                    Some(PendingExtensionDelete::Script(pid)) if pid == &def.id
                );
                let scope_label = if def.is_global() {
                    "Global".to_string()
                } else {
                    let short = std::path::Path::new(&def.workspace_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&def.workspace_path);
                    format!("Project: {short}")
                };

                container = container.child(
                    div()
                        .w_full()
                        .px(px(14.0))
                        .py(px(12.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_card)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.0))
                                        .child(
                                            div()
                                                .text_sm()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text_primary)
                                                .child(def.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(4.0))
                                                .bg(p.bg_raised)
                                                .text_size(px(10.5))
                                                .text_color(p.text_muted)
                                                .child(scope_label),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(p.text_muted)
                                                .child(format!("{}s timeout", def.timeout_secs)),
                                        ),
                                )
                                .when(!def.description.trim().is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_xs()
                                            .text_color(p.text_secondary)
                                            .child(def.description.clone()),
                                    )
                                })
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .child(def.command.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "ext-script-run-{}",
                                            def.id
                                        )))
                                        .px(px(10.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .bg(if is_running {
                                            p.bg_raised
                                        } else {
                                            p.btn_primary_bg
                                        })
                                        .hover(|s| {
                                            s.bg(if is_running {
                                                p.bg_raised
                                            } else {
                                                p.btn_primary_hover
                                            })
                                        })
                                        .cursor_pointer()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if is_running {
                                            p.text_muted
                                        } else {
                                            p.btn_primary_ink
                                        })
                                        .child(if is_running { "..." } else { "Chạy" })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.handle_scripts_run(def_run.clone(), cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "ext-script-edit-{}",
                                            def.id
                                        )))
                                        .px(px(8.0))
                                        .py(px(5.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(p.border_hairline)
                                        .bg(p.bg_raised)
                                        .hover(|s| s.bg(p.bg_hover))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child("Sửa")
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.handle_scripts_begin_edit(
                                                id_edit.clone(),
                                                window,
                                                cx,
                                            );
                                        })),
                                )
                                .when(pending_delete, |el| {
                                    el.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ext-script-del-confirm-{}",
                                                def.id
                                            )))
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(p.status_negative)
                                            .cursor_pointer()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0xffffff))
                                            .child("Xác nhận xoá")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.handle_scripts_delete(
                                                    id_del_confirm.clone(),
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ext-script-del-cancel-{}",
                                                def.id
                                            )))
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(p.bg_raised)
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(p.text_secondary)
                                            .child("Hủy")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.state.extensions.pending_delete = None;
                                                cx.notify();
                                            })),
                                    )
                                })
                                .when(!pending_delete, |el| {
                                    el.child(
                                        div()
                                            .id(SharedString::from(format!(
                                                "ext-script-del-{}",
                                                def.id
                                            )))
                                            .px(px(8.0))
                                            .py(px(5.0))
                                            .rounded(px(6.0))
                                            .bg(p.bg_raised)
                                            .hover(|s| s.bg(p.bg_hover))
                                            .cursor_pointer()
                                            .text_xs()
                                            .text_color(p.status_negative)
                                            .child("Xoá")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.state.extensions.pending_delete = Some(
                                                    PendingExtensionDelete::Script(id_del.clone()),
                                                );
                                                cx.notify();
                                            })),
                                    )
                                }),
                        ),
                );
            }
        }

        if let Some(out_box) = self.render_scripts_output_box(cx) {
            container = container.child(out_box);
        }

        container
    }

    pub(crate) fn render_ext_modal(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let ext = &self.state.extensions;
        if ext.active_modal == ExtensionsModalKind::None {
            return None;
        }

        let input_box = |entity: &gpui::Entity<crate::composer::ComposerView>| {
            div()
                .w_full()
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_strong)
                .bg(p.bg_session_detail)
                .child(entity.clone())
        };
        let label = |text: &'static str| {
            div()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child(text)
        };

        let (title_text, body) = match ext.active_modal {
            ExtensionsModalKind::SubagentEditor => {
                let d = &ext.subagent_draft;
                let mut b = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(label("Handle (@...)"))
                    .child(input_box(&self.ext_name_input))
                    .child(label("Display name"))
                    .child(input_box(&self.ext_title_input))
                    .child(label("Description"))
                    .child(input_box(&self.ext_desc_input))
                    .child(label("Instructions"))
                    .child(input_box(&self.ext_body_input))
                    .child(label("Preferred skills (comma-separated)"))
                    .child(input_box(&self.ext_skills_input))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("ext-sub-perm-toggle")
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(if d.permission_mode == "read_only" {
                                        p.accent_amber_border
                                    } else {
                                        p.border_strong
                                    })
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        let cur = &mut this
                                            .state
                                            .extensions
                                            .subagent_draft
                                            .permission_mode;
                                        *cur = if cur == "read_only" {
                                            "default".to_string()
                                        } else {
                                            "read_only".to_string()
                                        };
                                        cx.notify();
                                    }))
                                    .child(if d.permission_mode == "read_only" {
                                        "Permissions: Read-only"
                                    } else {
                                        "Permissions: Default"
                                    }),
                            )
                            .child(
                                div()
                                    .id("ext-sub-save-btn")
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(p.btn_primary_bg)
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.btn_primary_ink)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.save_ext_subagent(cx);
                                    }))
                                    .child("Save Subagent"),
                            ),
                    );
                b = b.child(render_sync_target_toggles(d.sync_targets, "sub", p, cx));
                (
                    if d.editing_id.is_some() {
                        "Edit Custom Subagent"
                    } else {
                        "New Custom Subagent"
                    },
                    b,
                )
            }
            ExtensionsModalKind::SkillEditor => {
                let d = &ext.skill_draft;
                let mut b = div().flex().flex_col().gap(px(8.0));
                if d.editing_path.is_none() {
                    b = b
                        .child(label("Slug"))
                        .child(input_box(&self.ext_name_input));
                }
                b = b
                    .child(label("Description"))
                    .child(input_box(&self.ext_desc_input))
                    .child(label("SKILL.md content"))
                    .child(input_box(&self.ext_body_input))
                    .child(render_model_binding_mode_row(
                        &d.model_binding,
                        "skill",
                        p,
                        cx,
                    ))
                    .child(label("Model ID (when Pinned)"))
                    .child(input_box(&self.ext_skills_input))
                    .child(
                        div()
                            .id("ext-skill-save-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.save_ext_skill(cx);
                            }))
                            .child("Save Skill"),
                    );
                (
                    if d.editing_path.is_some() {
                        "Edit SKILL.md"
                    } else {
                        "New Skill"
                    },
                    b,
                )
            }
            ExtensionsModalKind::SkillOverlayEditor => {
                let d = &ext.skill_overlay_draft;
                let b = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(render_model_binding_mode_row(
                        &d.model_binding,
                        "overlay",
                        p,
                        cx,
                    ))
                    .child(label("Model ID (when Pinned)"))
                    .child(input_box(&self.ext_skills_input))
                    .child(
                        div()
                            .id("ext-overlay-save-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.save_ext_skill_overlay(cx);
                            }))
                            .child("Save Model Binding"),
                    );
                ("Model Binding cho Skill", b)
            }
            ExtensionsModalKind::SkillDuplicate => {
                let b = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(label("New slug"))
                    .child(input_box(&self.ext_name_input))
                    .child(
                        div()
                            .id("ext-dup-save-btn")
                            .px(px(12.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(p.btn_primary_bg)
                            .cursor_pointer()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.submit_ext_duplicate_skill(cx);
                            }))
                            .child("Duplicate Skill"),
                    );
                ("Duplicate Skill", b)
            }
            ExtensionsModalKind::McpEditor => {
                let d = &ext.mcp_draft;
                let mut b = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(label("Server name"))
                    .child(input_box(&self.ext_name_input))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("ext-mcp-tr-stdio")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(if d.transport == MCPTransport::Stdio {
                                        p.focus_ring
                                    } else {
                                        p.border_strong
                                    })
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.extensions.mcp_draft.transport =
                                            MCPTransport::Stdio;
                                        cx.notify();
                                    }))
                                    .child("stdio"),
                            )
                            .child(
                                div()
                                    .id("ext-mcp-tr-http")
                                    .px(px(10.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(if d.transport == MCPTransport::Http {
                                        p.focus_ring
                                    } else {
                                        p.border_strong
                                    })
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.extensions.mcp_draft.transport =
                                            MCPTransport::Http;
                                        cx.notify();
                                    }))
                                    .child("http"),
                            ),
                    )
                    .child(label(if d.transport == MCPTransport::Stdio {
                        "Command"
                    } else {
                        "URL"
                    }))
                    .child(input_box(&self.ext_title_input));
                if d.transport == MCPTransport::Stdio {
                    b = b
                        .child(label("Args (space-separated)"))
                        .child(input_box(&self.ext_desc_input));
                }
                b = b
                    .child(label("Description"))
                    .child(input_box(&self.ext_body_input))
                    .child(label(if d.transport == MCPTransport::Stdio {
                        "Add Env (KEY / VALUE)"
                    } else {
                        "Add Header (KEY / VALUE)"
                    }))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.0))
                            .child(div().flex_1().child(input_box(&self.ext_kv_key_input)))
                            .child(div().flex_1().child(input_box(&self.ext_kv_val_input)))
                            .child(
                                div()
                                    .id("ext-mcp-kv-add")
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(6.0))
                                    .bg(p.bg_hover)
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.state.extensions.add_mcp_kv_row();
                                        this.ext_kv_key_input
                                            .update(cx, |i, cx| i.restore_text(String::new(), cx));
                                        this.ext_kv_val_input
                                            .update(cx, |i, cx| i.restore_text(String::new(), cx));
                                        cx.notify();
                                    }))
                                    .child("+"),
                            ),
                    );
                let rows = if d.transport == MCPTransport::Stdio {
                    &d.env_rows
                } else {
                    &d.header_rows
                };
                if !rows.is_empty() {
                    let mut list = div().flex().flex_col().gap(px(3.0));
                    for r in rows {
                        list =
                            list.child(div().text_size(px(11.0)).text_color(p.text_muted).child(
                                format!(
                                    "{} = {}",
                                    r.key,
                                    if r.is_secret {
                                        "•••• (secret)"
                                    } else {
                                        &r.value
                                    }
                                ),
                            ));
                    }
                    b = b.child(list);
                }
                b = b
                    .child(render_sync_target_toggles(d.sync_targets, "mcp", p, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("ext-mcp-test-draft-btn")
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.focus_ring)
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.test_ext_mcp_draft(cx);
                                    }))
                                    .child(if ext.draft_testing {
                                        "Testing..."
                                    } else {
                                        "Test connection"
                                    }),
                            )
                            .child(
                                div()
                                    .id("ext-mcp-save-btn")
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(p.btn_primary_bg)
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.btn_primary_ink)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.save_ext_mcp(cx);
                                    }))
                                    .child("Save MCP"),
                            ),
                    );
                if let Some(res) = &ext.draft_test_result {
                    b = b.child(render_probe_result_panel(res, p));
                }
                (
                    if d.editing_id.is_some() {
                        "Edit MCP Server"
                    } else {
                        "Add MCP Server"
                    },
                    b,
                )
            }
            ExtensionsModalKind::McpImportJson => {
                let mut b = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .child(label("Paste JSON / JSONC (mcpServers, mcp, or direct map)"))
                    .child(input_box(&self.ext_desc_input))
                    .child(
                        div()
                            .flex()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .id("ext-import-preview-btn")
                                    .px(px(10.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_strong)
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.submit_ext_import_json(true, cx);
                                    }))
                                    .child("Preview"),
                            )
                            .child(
                                div()
                                    .id("ext-import-apply-btn")
                                    .px(px(12.0))
                                    .py(px(5.0))
                                    .rounded(px(6.0))
                                    .bg(p.btn_primary_bg)
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.btn_primary_ink)
                                    .on_click(cx.listener(|this, _e, _w, cx| {
                                        this.submit_ext_import_json(false, cx);
                                    }))
                                    .child("Import MCPs"),
                            ),
                    );
                for srv in &ext.mcp_import_draft.preview {
                    b = b.child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("• {} ({:?})", srv.name, srv.transport)),
                    );
                }
                ("Import MCP from JSON / JSONC", b)
            }
            ExtensionsModalKind::None => return None,
        };

        let _ = title_text;
        Some(
            div()
                .id("ext-modal-backdrop")
                .occlude()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .w_full()
                .h_full()
                .bg(crate::theme::modal_backdrop_color(self.state.theme.mode, p))
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.extensions.close_modal();
                    cx.notify();
                }))
                .child(crate::motion::with_modal_enter(
                    div()
                        .id("ext-modal-card")
                        .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .w(px(560.0))
                        .max_w_full()
                        .max_h(px(620.0))
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_raised)
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .px(px(14.0))
                                .py(px(10.0))
                                .border_b_1()
                                .border_color(p.border_hairline)
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(title_text),
                                )
                                .child(
                                    div()
                                        .id("ext-modal-close-btn")
                                        .px(px(8.0))
                                        .py(px(2.0))
                                        .rounded(px(4.0))
                                        .cursor_pointer()
                                        .text_xs()
                                        .text_color(p.text_muted)
                                        .on_click(cx.listener(|this, _e, _w, cx| {
                                            this.state.extensions.close_modal();
                                            cx.notify();
                                        }))
                                        .child("✕"),
                                ),
                        )
                        .child(
                            div()
                                .id("ext-modal-scroll")
                                .flex_1()
                                .min_h(px(0.0))
                                .overflow_y_scroll()
                                .p(px(14.0))
                                .child(body),
                        ),
                    "anim-ext-modal",
                ))
                .into_any_element(),
        )
    }

    pub(crate) fn render_ext_composer_pills(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mut col = div().flex().flex_col().gap(px(4.0));
        let mut has_any = false;

        if let Some(hint) = self.state.skill_model_hint.clone() {
            has_any = true;
            let model_text = hint
                .applied_model
                .as_deref()
                .map(|m| format!(" ({m})"))
                .unwrap_or_default();
            col = col.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.333, p))
                    .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.086, p))
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xbfdbfe, p))
                    .child(format!(
                        "Model from /{}: {}{}",
                        hint.skill_name,
                        hint.applied_agent.display_name(),
                        model_text
                    ))
                    .child(
                        div()
                            .id("ext-skill-hint-undo")
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.200, p))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                if let Some(prev) = this.state.skill_model_hint.take() {
                                    if this.state.new_session_draft.is_some() {
                                        this.state.set_draft_agent_type(prev.prev_agent);
                                    } else if let Some(sid) = this.state.selected_session_id.clone()
                                    {
                                        if this
                                            .state
                                            .active_session()
                                            .is_some_and(|s| s.agent_type == prev.prev_agent)
                                        {
                                            this.state.selected_agent_by_session.remove(&sid);
                                        } else {
                                            this.state
                                                .selected_agent_by_session
                                                .insert(sid, prev.prev_agent);
                                        }
                                    }
                                    this.state.set_model_for_active(prev.prev_model);
                                    this.sync_composer_state(cx);
                                    cx.notify();
                                }
                            }))
                            .child("Undo"),
                    ),
            );
        }

        has_any.then_some(col)
    }

    /// Amber `SkillChipBar` rendered at the top of `composer_card` when the draft
    /// starts with `/skill` or `$skill` (mirrors Go's `SkillChipBar.tsx`).
    pub(crate) fn render_composer_skill_chip_bar(
        &self,
        active_agent: &AgentType,
        editable: bool,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let prompt_text = self.composer.read(cx).content().to_string();
        let active_skills = self.state.active_skills();
        let active_skill =
            crate::prompt_mention_bars::extract_leading_skill(&prompt_text, &active_skills)?;
        let expected_prefix = crate::prompt_mention_bars::skill_prefix_for_agent(active_agent);
        let has_prefix_mismatch = active_skill.prefix != expected_prefix;
        let expected_token =
            crate::prompt_mention_bars::format_skill_token(&active_skill.name, active_agent);

        let amber = 0xf59e0bu32;
        let amber_border = crate::theme::status_tint_for_hex(amber, 0.36, p);
        let amber_bg = crate::theme::status_tint_for_hex(amber, 0.09, p);
        let pill_bg = crate::theme::status_tint_for_hex(amber, 0.16, p);
        let pill_ink = crate::theme::status_ink_for_hex(0xfcd34d, p);

        let mut main_row = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(7.0))
            .child(
                div()
                    .flex_shrink_0()
                    .h(px(22.0))
                    .px(px(8.0))
                    .rounded_full()
                    .border_1()
                    .border_color(amber_border)
                    .bg(pill_bg)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(crate::icons::icon(
                        crate::icons::IconName::Command,
                        pill_ink,
                        px(11.5),
                    ))
                    .child(
                        div()
                            .font_family("Menlo")
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pill_ink)
                            .child(active_skill.raw_token.clone()),
                    ),
            );

        if let Some(source) = active_skill.source {
            main_row = main_row.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(source),
            );
        }

        if has_prefix_mismatch {
            let convert_agent = active_agent.clone();
            let convert_label = format!("Use {expected_token} for {}", active_agent.display_name());
            main_row = main_row.child(
                div()
                    .id("composer-skill-convert-btn")
                    .flex_shrink_0()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(amber_border)
                    .bg(pill_bg)
                    .text_size(px(11.0))
                    .text_color(pill_ink)
                    .when(editable, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.opacity(0.88))
                            .on_click(cx.listener(move |this, _e, _w, cx| {
                                let cur = this.composer.read(cx).content().to_string();
                                let next =
                                    crate::prompt_mention_bars::convert_leading_skill_for_agent(
                                        &cur,
                                        &convert_agent,
                                    );
                                let old_len = cur.len();
                                let new_len = next.len();
                                this.composer.update(cx, |composer, cx| {
                                    composer.replace_byte_range(
                                        0..old_len,
                                        &next,
                                        Some(new_len),
                                        cx,
                                    );
                                });
                                this.sync_composer_state(cx);
                                cx.notify();
                            }))
                    })
                    .child(convert_label),
            );
        } else if let Some(desc) = active_skill.description {
            main_row = main_row.child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(p.text_secondary)
                    .child(desc),
            );
        }

        let remove_skill_name = active_skill.name.clone();
        let remove_btn =
            div()
                .id("composer-skill-remove-btn")
                .flex_shrink_0()
                .w(px(20.0))
                .h(px(20.0))
                .rounded(px(4.0))
                .flex()
                .items_center()
                .justify_center()
                .when(editable, |el| {
                    el.cursor_pointer()
                        .hover(|s| s.bg(pill_bg))
                        .on_click(cx.listener(move |this, _e, _w, cx| {
                            let cur = this.composer.read(cx).content().to_string();
                            let next = crate::prompt_mention_bars::strip_leading_skill(&cur);
                            let old_len = cur.len();
                            this.composer.update(cx, |composer, cx| {
                                composer.replace_byte_range(0..old_len, &next, Some(0), cx);
                            });
                            if this.state.skill_model_hint.as_ref().is_some_and(|h| {
                                h.skill_name.eq_ignore_ascii_case(&remove_skill_name)
                            }) {
                                this.state.skill_model_hint = None;
                            }
                            this.sync_composer_state(cx);
                            cx.notify();
                        }))
                })
                .child(crate::icons::icon(
                    crate::icons::IconName::X,
                    p.text_muted,
                    px(12.0),
                ));

        Some(
            div()
                .w_full()
                .rounded_t(px(13.0))
                .px(px(12.0))
                .py(px(7.0))
                .bg(amber_bg)
                .border_b_1()
                .border_color(amber_border)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(main_row)
                .child(remove_btn),
        )
    }

    /// `AgentMentionPreviewBar` rendered inside `composer_card` when the draft
    /// mentions built-in coding agents (`@agy`, `@codex`, `@opencode`, `@cline`, `@grok`, `@devin`)
    /// or custom subagents (single routing or multi-agent chain).
    pub(crate) fn render_composer_agent_mention_preview_bar(
        &self,
        active_agent: &AgentType,
        editable: bool,
        is_first_child: bool,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let prompt_text = self.composer.read(cx).content().to_string();
        if self.state.dismissed_subagent_mention_prompt.as_deref() == Some(prompt_text.as_str()) {
            return None;
        }
        let ws = self
            .state
            .new_session_draft
            .as_ref()
            .map(|d| d.workspace_path.as_str())
            .or_else(|| {
                self.state
                    .active_session()
                    .map(|s| s.workspace_path.as_str())
            })
            .unwrap_or("");
        let scoped = agent_desk_core::extensions::get_scoped_subagents(
            &self.state.extensions.summary.subagents,
            ws,
            "",
        );
        let parsed = crate::prompt_mention_bars::parse_agent_mention_prompt(
            &prompt_text,
            &scoped,
            active_agent,
        );

        let (main_content, error_msg) = match parsed {
            crate::prompt_mention_bars::ParsedAgentMentionPrompt::None => return None,
            crate::prompt_mention_bars::ParsedAgentMentionPrompt::Single {
                agent_type,
                display_name,
                subagent_handle,
                read_only,
                resolved_model,
                error,
                ..
            } => {
                let mut row = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(crate::icons::agent_logo(
                        &agent_type,
                        p.text_primary,
                        px(14.0),
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("Routing to"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(display_name),
                    );
                if let Some(sub_h) = subagent_handle {
                    row = row
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .bg(crate::theme::status_tint_for_hex(0xa855f7, 0.16, p))
                                .font_family("Menlo")
                                .text_size(px(11.0))
                                .text_color(crate::theme::status_ink_for_hex(0xd8b4fe, p))
                                .child(format!("@{sub_h}")),
                        )
                        .child(
                            div()
                                .px(px(5.0))
                                .py(px(1.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_card)
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child(agent_type.display_name().to_string()),
                        );
                }
                if read_only {
                    row = row.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(crate::theme::status_tint_for_hex(0x3b82f6, 0.35, p))
                            .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.12, p))
                            .text_size(px(10.5))
                            .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                            .child("Read-only"),
                    );
                }
                if let Some(model) = resolved_model {
                    row = row.child(
                        div()
                            .px(px(5.0))
                            .py(px(1.0))
                            .rounded(px(4.0))
                            .bg(p.bg_hover)
                            .text_size(px(10.5))
                            .text_color(p.text_secondary)
                            .child(model),
                    );
                }
                (row, error)
            }
            crate::prompt_mention_bars::ParsedAgentMentionPrompt::Multi {
                segments, error, ..
            } => {
                let mut chain = div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(5.0));
                for (idx, seg) in segments.into_iter().enumerate() {
                    if idx > 0 {
                        chain = chain.child(crate::icons::icon(
                            crate::icons::IconName::ArrowRight,
                            p.text_muted,
                            px(12.0),
                        ));
                    }
                    let mut chip = div()
                        .flex_shrink_0()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if seg.is_empty {
                            crate::theme::status_tint_for_hex(0xf59e0b, 0.40, p)
                        } else {
                            p.border_hairline
                        })
                        .bg(p.bg_card)
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(crate::icons::agent_logo(
                            &seg.agent_type,
                            p.text_primary,
                            px(12.0),
                        ))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .child(format!("{}. {}", idx.saturating_add(1), seg.display_name)),
                        );
                    if let Some(sub_h) = seg.subagent_handle {
                        chip = chip.child(
                            div()
                                .font_family("Menlo")
                                .text_size(px(10.5))
                                .text_color(p.text_muted)
                                .child(format!("@{sub_h}")),
                        );
                    }
                    if seg.read_only {
                        chip = chip.child(
                            div()
                                .px(px(4.0))
                                .rounded(px(3.0))
                                .bg(crate::theme::status_tint_for_hex(0x3b82f6, 0.14, p))
                                .text_size(px(10.0))
                                .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                .child("Read-only"),
                        );
                    }
                    chain = chain.child(chip);
                }
                (chain, error)
            }
        };

        let has_error = error_msg.is_some();
        let dismiss_text = prompt_text;
        let dismiss_btn = div()
            .id("ext-subagent-mention-dismiss")
            .flex_shrink_0()
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(5.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .items_center()
            .gap(px(4.0))
            .text_size(px(11.0))
            .text_color(p.text_secondary)
            .when(editable, |el| {
                el.cursor_pointer()
                    .hover(|s| s.bg(p.bg_hover))
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        this.state.dismissed_subagent_mention_prompt = Some(dismiss_text.clone());
                        cx.notify();
                    }))
            })
            .child(crate::icons::icon(
                crate::icons::IconName::X,
                p.text_muted,
                px(11.0),
            ))
            .child("Send as plain text");

        let mut bar = div()
            .w_full()
            .when(is_first_child, |el| el.rounded_t(px(13.0)))
            .px(px(12.0))
            .py(px(7.0))
            .bg(if has_error {
                crate::theme::status_tint_for_hex(0xef4444, 0.08, p)
            } else {
                p.bg_raised
            })
            .border_b_1()
            .border_color(if has_error {
                crate::theme::status_tint_for_hex(0xef4444, 0.35, p)
            } else {
                p.border_hairline
            })
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(main_content)
                    .child(dismiss_btn),
            );

        if let Some(err) = error_msg {
            let err_ink = crate::theme::status_ink_for_hex(0xf87171, p);
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.5))
                    .text_color(err_ink)
                    .child(crate::icons::icon(
                        crate::icons::IconName::AlertTriangle,
                        err_ink,
                        px(12.0),
                    ))
                    .child(err),
            );
        }

        Some(bar)
    }

    pub(crate) fn apply_skill_model_binding_on_select(
        &mut self,
        skill_name: &str,
        cx: &mut Context<Self>,
    ) {
        let Some(skill) = self
            .state
            .active_skills()
            .into_iter()
            .find(|s| s.name == skill_name)
            .cloned()
        else {
            return;
        };
        let current_agent = self.state.active_composer_agent_type();
        let current_model = self.state.effective_model_for_active();
        if let Some(hint) = self.state.extensions.resolve_skill_model_hint(
            &skill,
            &current_agent,
            current_model.as_deref(),
        ) {
            if self.state.new_session_draft.is_some() {
                self.state.set_draft_agent_type(hint.applied_agent.clone());
            } else if let Some(sid) = self.state.selected_session_id.clone() {
                self.state
                    .selected_agent_by_session
                    .insert(sid, hint.applied_agent.clone());
            }
            self.state.set_model_for_active(hint.applied_model.clone());
            self.state.skill_model_hint = Some(hint);
            cx.notify();
        }
    }

    pub(crate) fn observe_ext_input_change(
        &mut self,
        which: &'static str,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let modal = self.state.extensions.active_modal.clone();
        match which {
            "search" => {
                if self.state.chat_view_mode != ChatViewMode::Extensions {
                    return;
                }
                self.state.extensions.search_query = text;
            }
            "name" => match modal {
                ExtensionsModalKind::SubagentEditor => {
                    self.state.extensions.subagent_draft.handle = text;
                }
                ExtensionsModalKind::SkillEditor => {
                    self.state.extensions.skill_draft.slug = text;
                }
                ExtensionsModalKind::SkillDuplicate => {
                    self.state.extensions.skill_duplicate_draft.target_slug = text;
                }
                ExtensionsModalKind::McpEditor => {
                    self.state.extensions.mcp_draft.name = text;
                }
                _ => return,
            },
            "title" => match modal {
                ExtensionsModalKind::SubagentEditor => {
                    self.state.extensions.subagent_draft.name = text;
                }
                ExtensionsModalKind::McpEditor => {
                    if self.state.extensions.mcp_draft.transport == MCPTransport::Stdio {
                        self.state.extensions.mcp_draft.command = text;
                    } else {
                        self.state.extensions.mcp_draft.url = text;
                    }
                }
                _ => return,
            },
            "desc" => match modal {
                ExtensionsModalKind::SubagentEditor => {
                    self.state.extensions.subagent_draft.description = text;
                }
                ExtensionsModalKind::SkillEditor => {
                    self.state.extensions.skill_draft.description = text;
                }
                ExtensionsModalKind::McpEditor => {
                    self.state.extensions.mcp_draft.args_text = text;
                }
                ExtensionsModalKind::McpImportJson => {
                    self.state.extensions.mcp_import_draft.raw = text;
                }
                _ => return,
            },
            "body" => match modal {
                ExtensionsModalKind::SubagentEditor => {
                    self.state.extensions.subagent_draft.instructions = text;
                }
                ExtensionsModalKind::SkillEditor => {
                    self.state.extensions.skill_draft.body = text;
                }
                ExtensionsModalKind::McpEditor => {
                    self.state.extensions.mcp_draft.description = text;
                }
                _ => return,
            },
            "skills" => match modal {
                ExtensionsModalKind::SubagentEditor => {
                    self.state.extensions.subagent_draft.skill_names_csv = text;
                }
                ExtensionsModalKind::SkillEditor => {
                    self.state.extensions.skill_draft.model_binding.pinned_model = text;
                }
                ExtensionsModalKind::SkillOverlayEditor => {
                    self.state
                        .extensions
                        .skill_overlay_draft
                        .model_binding
                        .pinned_model = text;
                }
                _ => return,
            },
            "kv_key" => {
                if modal != ExtensionsModalKind::McpEditor {
                    return;
                }
                self.state.extensions.mcp_draft.new_kv_key = text;
            }
            "kv_val" => {
                if modal != ExtensionsModalKind::McpEditor {
                    return;
                }
                self.state.extensions.mcp_draft.new_kv_value = text;
            }
            _ => return,
        }
        cx.notify();
    }
}

fn render_sync_target_toggles(
    targets: ExtensionSyncTargets,
    prefix: &'static str,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> Div {
    let mut row = div().flex().flex_wrap().gap(px(6.0));
    for (cli, label, enabled) in [
        (AgentType::Antigravity, "Antigravity", targets.antigravity),
        (AgentType::OpenCode, "OpenCode", targets.opencode),
        (AgentType::Codex, "Codex", targets.codex),
    ] {
        let cli_c = cli.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!(
                    "ext-tgt-{prefix}-{}",
                    cli.as_str()
                )))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if enabled {
                    p.accent_primary
                } else {
                    p.border_strong
                })
                .bg(if enabled {
                    ext_tinted(p.accent_primary, 0.15)
                } else {
                    p.bg_raised
                })
                .cursor_pointer()
                .text_xs()
                .text_color(if enabled {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    let t = match prefix {
                        "sub" => &mut this.state.extensions.subagent_draft.sync_targets,
                        "mcp" => &mut this.state.extensions.mcp_draft.sync_targets,
                        _ => return,
                    };
                    match cli_c {
                        AgentType::Antigravity => t.antigravity = !t.antigravity,
                        AgentType::OpenCode => t.opencode = !t.opencode,
                        AgentType::Codex => t.codex = !t.codex,
                        _ => {}
                    }
                    cx.notify();
                }))
                .child(label),
        );
    }
    row
}

fn render_model_binding_mode_row(
    binding: &ExtensionModelBinding,
    prefix: &'static str,
    p: &ThemeTokens,
    cx: &mut Context<AgentDeskView>,
) -> Div {
    let mut row = div().flex().flex_wrap().gap(px(6.0));
    for (mode, label) in [
        (ExtensionModelMode::Inherit, "Inherit"),
        (ExtensionModelMode::PerAgent, "Theo CLI"),
        (ExtensionModelMode::Pinned, "Pinned"),
    ] {
        let active = binding.mode == mode;
        row = row.child(
            div()
                .id(SharedString::from(format!("ext-mb-{prefix}-{label}")))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if active {
                    p.accent_primary
                } else {
                    p.border_strong
                })
                .bg(if active {
                    ext_tinted(p.accent_primary, 0.15)
                } else {
                    p.bg_raised
                })
                .cursor_pointer()
                .text_xs()
                .text_color(if active {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(move |this, _e, _w, cx| {
                    let b = match prefix {
                        "skill" => &mut this.state.extensions.skill_draft.model_binding,
                        "overlay" => &mut this.state.extensions.skill_overlay_draft.model_binding,
                        _ => return,
                    };
                    b.mode = mode;
                    if mode == ExtensionModelMode::Pinned && b.pinned_agent.is_none() {
                        b.pinned_agent = Some(AgentType::Antigravity);
                    }
                    cx.notify();
                }))
                .child(label),
        );
    }
    if binding.mode == ExtensionModelMode::Pinned {
        for agent in all_agents() {
            let active = binding.pinned_agent.as_ref() == Some(&agent);
            let ag_c = agent.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "ext-mb-ag-{prefix}-{}",
                        agent.as_str()
                    )))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(if active {
                        p.status_positive_border
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        p.status_positive_surface
                    } else {
                        p.bg_raised
                    })
                    .cursor_pointer()
                    .text_size(px(11.0))
                    .text_color(if active {
                        p.status_positive_ink
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _e, _w, cx| {
                        let b = match prefix {
                            "skill" => &mut this.state.extensions.skill_draft.model_binding,
                            "overlay" => {
                                &mut this.state.extensions.skill_overlay_draft.model_binding
                            }
                            _ => return,
                        };
                        b.pinned_agent = Some(ag_c.clone());
                        cx.notify();
                    }))
                    .child(agent.display_name().to_string()),
            );
        }
    }
    row
}

fn render_probe_result_panel(res: &MCPTestResult, p: &ThemeTokens) -> Div {
    let (border, bg, ink) = if res.ok {
        (
            p.status_positive_border,
            p.status_positive_surface,
            p.status_positive_ink,
        )
    } else {
        (
            p.status_negative_border,
            p.status_negative_surface,
            p.status_negative_ink,
        )
    };
    let mut panel = div()
        .w_full()
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .justify_between()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ink)
                .child(if res.ok {
                    "Connection succeeded"
                } else {
                    "Connection test failed"
                })
                .child(format!("{} ms", res.duration_ms)),
        );
    if !res.server_name.is_empty() {
        panel = panel.child(
            div()
                .text_size(px(11.0))
                .text_color(p.text_muted)
                .child(format!(
                    "Server: {} {}",
                    res.server_name, res.server_version
                )),
        );
    }
    if !res.error.is_empty() {
        panel = panel.child(
            div()
                .text_size(px(11.0))
                .text_color(p.status_negative_ink)
                .child(res.error.clone()),
        );
    }
    for tool in &res.tools {
        panel = panel.child(
            div()
                .font_family("Menlo")
                .text_size(px(11.0))
                .text_color(p.text_primary)
                .child(if tool.summary.is_empty() {
                    format!("• {}", tool.name)
                } else {
                    format!("• {}({})", tool.name, tool.summary)
                }),
        );
    }
    if !res.stderr.is_empty() {
        panel = panel.child(
            div()
                .font_family("Menlo")
                .text_size(px(10.0))
                .text_color(p.text_muted)
                .child(res.stderr.clone()),
        );
    }
    panel
}
