//! What the inspector's buttons do, including worktrees, git and subagents.
use super::*;

fn discard_worktree_prompt(id: &str, wt: Option<&orchestrator::WorktreeRecord>) -> String {
    let (name, path) = match wt {
        Some(w) if w.label.trim().is_empty() => (id, w.worktree_path.as_str()),
        Some(w) => (w.label.trim(), w.worktree_path.as_str()),
        None => (id, ""),
    };
    format!("Discard worktree \"{name}\" and all its uncommitted or detached changes?\n{path}")
        .trim_end()
        .to_owned()
}

/// The question to ask before a repository that would take in the home folder.
fn wide_repository_warning(dir: &Path, home: &Path) -> Option<&'static str> {
    use crate::platform::RealPath;
    let real = |p: &Path| p.real_path().unwrap_or_else(|_| p.to_owned());
    real(home).starts_with(real(dir)).then_some(
        "This would put your whole home folder under Git.\nUsually only a project folder gets a repository.",
    )
}

impl Desktop {
    /// Carries out what was asked for in the inspector.
    pub(super) fn inspector_command(&mut self, cmd: InspectorCommand) -> Result<(), String> {
        match cmd {
            InspectorCommand::SetBackend(val) => {
                self.ui.set_backend_value(&val);
                return self.handle(Action::Backend);
            }
            InspectorCommand::SetModel(val) => {
                self.ui.set_model_value(&val);
                return self.handle(Action::Model);
            }
            InspectorCommand::SetEffort(val) => {
                self.ui.set_effort_value(&val);
                return self.handle(Action::Effort);
            }
            InspectorCommand::SetMode(val) => {
                self.ui.set_mode_value(&val);
                return self.handle(Action::Mode);
            }
            InspectorCommand::SetAgent(val) => {
                self.ui.set_agent_value(&val);
                let s = &mut self.tabs[self.active].session;
                if s.live.is_none() {
                    s.agent = val;
                }
                self.refresh();
            }
            InspectorCommand::SelectSchema(slug) => {
                return self.handle(Action::SelectSchema(slug));
            }
            InspectorCommand::OpenSchemas => {
                self.open_schemas_dialog();
            }
            InspectorCommand::OpenSystemPrompt => {
                return self.handle(Action::OpenSystemPrompt);
            }
            InspectorCommand::RespondPermission {
                subagent_id,
                request_id,
                behavior,
            } => {
                if let Some(sub_id) = subagent_id {
                    if let Some(orch) = self.tabs[self.active].session.orchestrator.clone() {
                        orch.respond_permission(&sub_id, &request_id, &behavior)?;
                    }
                } else {
                    self.tabs[self.active]
                        .session
                        .resolve_main_permission(&request_id, &behavior)?;
                }
                self.refresh();
            }
            InspectorCommand::StopSubagent { id, is_native } => {
                if is_native {
                    let target_id = self.tabs[self.active]
                        .session
                        .find_native_subagent(&id)
                        .map(|t| {
                            if t.task_id.is_empty() {
                                t.id.clone()
                            } else {
                                t.task_id.clone()
                            }
                        })
                        .unwrap_or_else(|| id.clone());
                    self.tabs[self.active]
                        .session
                        .task_action("stop", &target_id)?;
                    if let Some(trace) =
                        self.tabs[self.active].session.native_subagents.get_mut(&id)
                    {
                        trace.status = "stopped".to_string();
                    }
                    self.sync_inspector_subagents();
                } else if let Some(orch) = self.tabs[self.active].session.orchestrator.clone() {
                    orch.stop_subagent(&id)?;
                    self.sync_inspector_subagents();
                    self.schedule_changes_refresh(self.active, true);
                    self.drain_changes_due();
                }
            }
            InspectorCommand::MessageSubagent {
                id,
                is_native,
                text,
            } => {
                if !is_native {
                    if let Some(orch) = self.tabs[self.active].session.orchestrator.clone() {
                        orch.message_subagent(&id, &text)?;
                        self.sync_inspector_subagents();
                    }
                }
            }
            InspectorCommand::RefreshSubagents => self.sync_inspector_subagents(),
            InspectorCommand::PostToChat {
                channel,
                group,
                text,
            } => {
                let tab = &self.tabs[self.active];
                let context = tab.id.to_string();
                let orch = tab
                    .session
                    .orchestrator
                    .clone()
                    .ok_or("This chat is no longer running.")?;
                if let Some(note) = orch.post_to_chat(&channel, &group, &text)? {
                    self.tabs[self.active].show(
                        &json!({"kind": "note", "text": format!("Posted in {channel}. {note}")}),
                    );
                }
                self.ui
                    .inspector
                    .chat_posted(&context, &channel, &group, &text);
                self.sync_inspector_subagents();
            }
            InspectorCommand::OpenSubagentTab { id, is_native } => {
                let s = &self.tabs[self.active].session;
                let info = if is_native {
                    s.find_native_subagent(&id).map(|t| {
                        (
                            if t.label.trim().is_empty() {
                                t.id.clone()
                            } else {
                                t.label.clone()
                            },
                            s.cwd.clone(),
                            s.backend.clone(),
                            if t.model.is_empty() {
                                s.model.clone()
                            } else {
                                t.model.clone()
                            },
                            s.effort.clone(),
                            t.transcript.clone(),
                            t.output.clone(),
                            t.error.clone(),
                        )
                    })
                } else {
                    s.orchestrator.as_ref().and_then(|o| {
                        o.subagent_snapshots()
                            .into_iter()
                            .find(|sn| sn.id == id)
                            .map(|sn| {
                                let label = if sn.label.trim().is_empty() {
                                    sn.id.clone()
                                } else {
                                    sn.label.clone()
                                };
                                let cwd = sn.worktree_path.unwrap_or(sn.cwd);
                                let transcript = sn.live_lines.join("\n");
                                (
                                    label, cwd, sn.backend, sn.model, sn.effort, transcript,
                                    sn.output, sn.error,
                                )
                            })
                    })
                };
                if let Some((
                    label,
                    target_cwd,
                    backend,
                    model,
                    effort,
                    transcript_text,
                    output_text,
                    error_opt,
                )) = info
                {
                    let mut new_sess = Session::new(&self.cfg);
                    if !backend.is_empty() {
                        new_sess.switch_backend(&backend, &self.cfg);
                    }
                    new_sess.cwd = target_cwd;
                    if !model.is_empty() {
                        new_sess.model = model;
                    }
                    if !effort.is_empty() {
                        new_sess.effort = effort;
                    }
                    new_sess.schema = s.schema.clone();
                    new_sess.title = label.clone();
                    self.open(new_sess);
                    let new_idx = self.tabs.len() - 1;
                    self.select(new_idx);
                    if let Some(log) = self.tabs[new_idx].log.as_mut() {
                        log.push(&json!({
                            "kind": "note",
                            "text": format!("Opened from subagent: {label}"),
                        }));
                        let body = if !transcript_text.trim().is_empty() {
                            transcript_text
                        } else {
                            output_text
                        };
                        if !body.trim().is_empty() {
                            log.push(&json!({
                                "kind": "block",
                                "key": format!("subagent:{id}"),
                                "block": "text",
                                "text": body,
                            }));
                        }
                        if let Some(err) = error_opt.filter(|e| !e.trim().is_empty()) {
                            log.push(&json!({"kind": "error", "text": err}));
                        }
                        log.flush();
                        log.scroll_to_end();
                    }
                }
            }
            InspectorCommand::RefreshChanges => {
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::OpenChangedFile { abs_path } => {
                sys::reveal(&abs_path)?;
            }
            InspectorCommand::RevertChangedFile {
                root,
                rel_path,
                status_code,
                is_untracked,
            } => {
                inspector::revert_changed_file(&root, &rel_path, &status_code, is_untracked)?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::ApplyWorktree(id) => {
                let wt = self.tabs[self.active]
                    .session
                    .orchestrator
                    .as_ref()
                    .and_then(|o| {
                        o.worktree_records()
                            .into_iter()
                            .find(|w| w.subagent_id == id)
                    })
                    .ok_or_else(|| format!("Worktree '{id}' not found"))?;
                let applied = git_ops::apply_worktree_changes(
                    Path::new(&wt.repo_root),
                    Path::new(&wt.worktree_path),
                    wt.base_oid.as_deref(),
                )?;
                let lbl = if wt.label.trim().is_empty() {
                    wt.subagent_id.as_str()
                } else {
                    wt.label.as_str()
                };
                self.ensure_tab_log(self.active);
                if let Some(log) = &mut self.tabs[self.active].log {
                    log.push(&json!({
                        "kind": "note",
                        "text": format!("Applied {applied} file(s) from worktree {lbl}"),
                    }));
                }
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::CreateWorktreePatch(id) => {
                let wt = self.tabs[self.active]
                    .session
                    .orchestrator
                    .as_ref()
                    .and_then(|o| {
                        o.worktree_records()
                            .into_iter()
                            .find(|w| w.subagent_id == id)
                    })
                    .ok_or_else(|| format!("Worktree '{id}' not found"))?;
                let patch_res = git_ops::generate_worktree_patch(
                    Path::new(&wt.worktree_path),
                    wt.base_oid.as_deref(),
                )?;
                if patch_res.patch.is_empty() {
                    return Err("Worktree has no changes to export as a patch.".into());
                }
                if let Some(save_path) = crate::file_dialog::save_file(
                    "Save worktree patch (.patch)",
                    Path::new(&wt.repo_root),
                    &format!("{id}.patch"),
                ) {
                    let final_path = if save_path.extension().is_none() {
                        save_path.with_extension("patch")
                    } else {
                        save_path
                    };
                    sys::write_atomic(&final_path, &patch_res.patch)?;
                    self.ensure_tab_log(self.active);
                    if let Some(log) = &mut self.tabs[self.active].log {
                        log.push(&json!({
                            "kind": "note",
                            "text": format!("Saved worktree patch to {}", final_path.display()),
                        }));
                    }
                }
            }
            InspectorCommand::DiscardWorktree(id) => {
                let records = self.tabs[self.active]
                    .session
                    .orchestrator
                    .as_ref()
                    .map(|o| o.worktree_records())
                    .unwrap_or_default();
                let wt = records.iter().find(|w| w.subagent_id == id);
                if crate::prompt::confirm(&discard_worktree_prompt(&id, wt), "Cancel", "Discard") {
                    if let Some(orch) = self.tabs[self.active].session.orchestrator.clone() {
                        orch.discard_worktree(&id)?;
                    }
                    self.sync_inspector_subagents();
                    self.schedule_changes_refresh(self.active, true);
                    self.drain_changes_due();
                }
            }
            InspectorCommand::StageFile(rel_path) => {
                let root = self.tabs[self.active]
                    .changes_snapshot
                    .as_ref()
                    .and_then(|snap| {
                        snap.entries
                            .iter()
                            .find(|e| e.rel_path == rel_path && e.worktree_label.is_none())
                            .map(|e| e.root.clone())
                    })
                    .unwrap_or_else(|| PathBuf::from(&self.tabs[self.active].session.cwd));
                git_ops::stage_file(&root, &rel_path)?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::UnstageFile(rel_path) => {
                let root = self.tabs[self.active]
                    .changes_snapshot
                    .as_ref()
                    .and_then(|snap| {
                        snap.entries
                            .iter()
                            .find(|e| e.rel_path == rel_path && e.worktree_label.is_none())
                            .map(|e| e.root.clone())
                    })
                    .unwrap_or_else(|| PathBuf::from(&self.tabs[self.active].session.cwd));
                git_ops::unstage_file(&root, &rel_path)?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::StageAll => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                git_ops::stage_all(Path::new(&cwd))?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::UnstageAll => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                git_ops::unstage_all(Path::new(&cwd))?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::OpenCommits => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                inspector::show_recent_commits_dialog(Path::new(&cwd), &self.theme);
            }
            InspectorCommand::DraftCommitMessage => {
                if let Some(snap) = &self.tabs[self.active].changes_snapshot {
                    let repo_entries: Vec<inspector::ChangeEntry> = snap
                        .entries
                        .iter()
                        .filter(|e| e.worktree_label.is_none())
                        .cloned()
                        .collect();
                    let staged: Vec<inspector::ChangeEntry> = repo_entries
                        .iter()
                        .filter(|e| inspector::is_entry_staged(&e.status_code))
                        .cloned()
                        .collect();
                    let target_entries = if staged.is_empty() {
                        repo_entries
                    } else {
                        staged
                    };
                    let diff_text: String = target_entries
                        .iter()
                        .map(|e| e.diff_text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let draft = git_ops::draft_commit_message(&target_entries, &diff_text);
                    if !draft.is_empty() {
                        self.ui.inspector.set_commit_message(&draft);
                    }
                }
            }
            InspectorCommand::CommitChanges(msg) => {
                let tab_id = self.tabs[self.active].id;
                let cwd = self.tabs[self.active].session.cwd.clone();
                // Enter in the message field gets here too while a commit runs.
                if !self.ui.inspector.begin_commit(&cwd) {
                    return Ok(());
                }
                let tx = self.tx;
                // Commit hooks can take minutes.
                std::thread::spawn(move || {
                    let result = git_ops::git_commit(Path::new(&cwd), &msg);
                    tx.send(Action::Committed {
                        tab_id,
                        cwd,
                        message: msg,
                        result,
                    });
                });
            }
            InspectorCommand::Push => {
                let tab_id = self.tabs[self.active].id;
                let cwd = self.tabs[self.active].session.cwd.clone();
                let Some(to) = self.ui.inspector.begin_push(&cwd) else {
                    return Ok(());
                };
                let tx = self.tx;
                std::thread::spawn(move || {
                    let result = crate::git_push::push(Path::new(&cwd), &to);
                    tx.send(Action::Pushed {
                        tab_id,
                        cwd,
                        result,
                    });
                });
            }
            InspectorCommand::RewindCheckpoint(turn_index) => {
                self.rewind_tab_to_turn(self.active, turn_index)?;
            }
            InspectorCommand::SetBudget {
                warn_cost_usd,
                max_cost_usd,
                warn_tokens,
                max_tokens,
            } => {
                let tab_id = self.tabs[self.active].id;
                self.tabs[self.active].session.set_budget(
                    warn_cost_usd,
                    max_cost_usd,
                    warn_tokens,
                    max_tokens,
                );
                let _ = self.tabs[self.active]
                    .session
                    .evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
                self.sync_inspector_status();
            }
            InspectorCommand::Compact => self.handle(Action::Compact)?,
            InspectorCommand::ClearBudgetCap => {
                self.tabs[self.active].session.clear_budget_cap();
                self.sync_inspector_status();
            }
            InspectorCommand::EditContextFile(path) => {
                if inspector::edit_context_file_dialog(&path, &self.theme)? {
                    self.inspector_scan = None;
                    self.sync_inspector_status();
                }
            }
            InspectorCommand::RevealContextFile(path) => {
                sys::reveal(&path)?;
            }
            InspectorCommand::OpenContextManager => {
                let entries = self.scan_for_inspector().context.clone();
                if inspector::show_context_manager_dialog(&entries, &self.theme) {
                    self.inspector_scan = None;
                    self.sync_inspector_status();
                }
            }
            InspectorCommand::ToggleSection(key) => {
                let s = &mut self.tabs[self.active].session;
                s.toggle_section(&key);
                self.ui.inspector.set_open_sections(&s.open_sections);
            }
            InspectorCommand::InitRepository(dir) => {
                if let Some(text) = wide_repository_warning(&dir, &crate::backends::home()) {
                    if !crate::prompt::confirm(text, "Cancel", "Initialize anyway") {
                        return Ok(());
                    }
                }
                git_ops::init_repository(&dir)?;
                self.schedule_changes_refresh(self.active, true);
                self.drain_changes_due();
            }
            InspectorCommand::ChooseFolder => {
                // A running agent stays in the folder it was started in.
                if self.tabs[self.active].session.live.is_none() {
                    return self.handle(Action::ChooseFolder);
                }
                return Err("Restart the agent to change its working folder.".into());
            }
            InspectorCommand::WidthPreview(new_w) => {
                self.ui.inspector_width = new_w.clamp(
                    inspector::MIN_INSPECTOR_WIDTH,
                    inspector::MAX_INSPECTOR_WIDTH,
                );
                self.ui.layout(
                    &mut self.tabs,
                    self.active,
                    self.peer,
                    self.side,
                    &self.theme,
                );
                self.ui.window.redraw();
            }
            InspectorCommand::WidthCommitted(new_w) => {
                let clamped = new_w.clamp(
                    inspector::MIN_INSPECTOR_WIDTH,
                    inspector::MAX_INSPECTOR_WIDTH,
                );
                self.ui.inspector_width = clamped;
                self.cfg["inspector_width"] = json!(clamped);
                self.persist()?;
                self.refresh();
            }
            InspectorCommand::TabChanged(tab) => {
                if tab == InspectorTab::Changes && self.tabs[self.active].changes_snapshot.is_none()
                {
                    self.schedule_changes_refresh(self.active, true);
                    self.drain_changes_due();
                } else {
                    self.sync_inspector();
                }
            }
        }
        Ok(())
    }

    pub(super) fn committed(
        &mut self,
        tab_id: usize,
        cwd: &str,
        message: &str,
        result: Result<String, String>,
    ) -> Result<(), String> {
        self.ui.inspector.end_commit(cwd, message, result.is_ok());
        // Hooks may have changed files even when they refused the commit.
        if let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) {
            if let Ok(summary) = &result {
                self.ensure_tab_log(i);
                self.tabs[i].show(&json!({
                    "kind": "note",
                    "text": format!("Committed: {summary}"),
                }));
            }
            self.schedule_changes_refresh(i, true);
            self.drain_changes_due();
        }
        result
            .map(|_| ())
            .map_err(|e| format!("Nothing was committed in {cwd}. Your message was kept.\n\n{e}"))
    }

    pub(super) fn pushed(
        &mut self,
        tab_id: usize,
        cwd: &str,
        result: Result<String, String>,
    ) -> Result<(), String> {
        self.ui.inspector.end_push(cwd);
        if let Some(i) = self.tabs.iter().position(|t| t.id == tab_id) {
            if let Ok(summary) = &result {
                self.ensure_tab_log(i);
                self.tabs[i].show(&json!({
                    "kind": "note",
                    "text": format!("Pushed {summary}"),
                }));
            }
            self.schedule_changes_refresh(i, true);
            self.drain_changes_due();
        }
        result
            .map(|_| ())
            .map_err(|e| format!("The push from {cwd} failed.\n\n{e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_of_the_whole_home_folder_needs_a_yes() {
        let home = crate::util::temp_dir("init-home");
        let project = home.join("project");
        std::fs::create_dir_all(&project).unwrap();
        assert!(wide_repository_warning(&home, &home).is_some());
        assert!(wide_repository_warning(home.parent().unwrap(), &home).is_some());
        assert!(wide_repository_warning(&project, &home).is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn discard_prompt_names_the_worktree() {
        let mut wt = orchestrator::WorktreeRecord {
            subagent_id: "sub-1".into(),
            label: "Reviewer".into(),
            repo_root: "/r".into(),
            worktree_path: "/w/sub-1".into(),
            base_oid: None,
        };
        let text = discard_worktree_prompt("sub-1", Some(&wt));
        assert!(text.contains("\"Reviewer\"") && text.ends_with("/w/sub-1"));
        wt.label.clear();
        assert!(discard_worktree_prompt("sub-1", Some(&wt)).contains("\"sub-1\""));
        assert!(discard_worktree_prompt("gone", None).contains("\"gone\""));
    }
}
