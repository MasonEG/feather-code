//! `handle`: what each `Action` does.
use super::*;

impl Desktop {
    /// Has every tab look at the plugins, agents and teams again.
    pub(super) fn reload_plugins(&mut self) {
        self.links_of = None;
        self.ui.load(&self.tabs[self.active], &self.cfg);
        self.ensure_orchestrator(self.active);
        for i in 0..self.tabs.len() {
            self.tabs[i].session.refresh_plugins(&self.cfg);
            if self.tabs[i].session.orchestrator.is_some() {
                self.ensure_orchestrator(i);
            }
        }
    }

    pub(crate) fn handle(&mut self, a: Action) -> Result<(), String> {
        self.sync_draft();
        let active = self.tabs[self.active].id;
        let files = self.tabs[self.active].session.attachments.len();
        let result = self.act(a);
        // Queued messages can go back into the draft, with their files, during any action or event.
        let changed = self.sync_draft();
        let tab = &self.tabs[self.active];
        if changed || (tab.id == active && tab.session.attachments.len() > files) {
            self.refresh();
        }
        result
    }

    fn act(&mut self, a: Action) -> Result<(), String> {
        match a {
            Action::TranscriptClick(id, spot) => {
                let mut load_lane: Option<(String, String)> = None;
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id) {
                    if let Some(log) = &mut tab.log {
                        if let transcript::ClickAction::LoadSubagent(tool_use_id) =
                            log.click(spot, &tab.session.cwd)?
                        {
                            let path = if !tab.session.history_path.is_empty() {
                                tab.session.history_path.clone()
                            } else if !tab.session.resume.is_empty() {
                                history::find_for_backend(&tab.session.backend, &tab.session.resume)
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            if !path.is_empty() {
                                load_lane = Some((path, tool_use_id));
                            }
                        }
                    }
                }
                if let Some((path, tool_use_id)) = load_lane {
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let _ = history::replay_subagents(&path, Some(&tool_use_id), &|mut ev| {
                            ev["replay"] = json!(true);
                            tx.send(Action::Event(id, ev));
                        });
                    });
                }
                return Ok(());
            }
            Action::InterviewRequest {
                tab_id,
                caller_label,
                request,
                reply_slot,
                shutdown_flag,
                deadline,
            } => {
                self.interview_queue.push_back(PendingInterview {
                    tab_id,
                    caller_label,
                    request,
                    reply_slot,
                    shutdown_flag,
                    deadline,
                });
                self.drain_interviews();
                return Ok(());
            }
            Action::WindowFocus(focused) => {
                self.ui.window_focused = focused;
                return Ok(());
            }
            Action::Suggest => {
                self.reopen_suggest();
                return Ok(());
            }
            Action::SuggestPick(key) => return self.pick_suggest(key),
            Action::SuggestClose => {
                self.close_suggest();
                return Ok(());
            }
            Action::FilesListed(tab, cwd, files) => {
                self.files_listed(tab, cwd, files);
                return Ok(());
            }
            Action::PickModel => {
                let tab = &self.tabs[self.active];
                let b = &self.ui.model_btn;
                let effort = self.ui.effort_value().unwrap_or("").to_owned();
                let old = self.ui.model_value().to_owned();
                let (model, new_effort) = crate::model_menu::pick(
                    &self.ui.window,
                    crate::chat_layout::Rect::new(b.x(), b.y(), b.w(), b.h()),
                    (&old, &effort),
                    &crate::ui::model_list_for(tab, &self.cfg),
                    |model| crate::ui::effort_choices_for(&tab.session, model),
                    &self.theme,
                );
                self.ui.message.take_focus().ok();
                if model != old {
                    return self.handle(Action::ModelEffort(model, new_effort));
                }
                if new_effort != effort {
                    self.ui.set_effort_value(&new_effort);
                    return self.handle(Action::Effort);
                }
                return Ok(());
            }
            Action::InsertEmoji => {
                let text = self.ui.message.value();
                let pos = (self.ui.message.position().max(0) as usize).min(text.len());
                let mark = (self.ui.message.mark().max(0) as usize).min(text.len());
                let (sel_start, sel_end) = if pos <= mark {
                    (pos, mark)
                } else {
                    (mark, pos)
                };
                let colon_token = if sel_start == sel_end {
                    crate::emoji::extract_colon_token(&text, pos)
                } else {
                    None
                };
                let initial_query = colon_token
                    .as_ref()
                    .map(|(_, _, q)| q.as_str())
                    .unwrap_or("");
                let anchor = Some((
                    self.ui.window.x() + self.ui.emoji_btn.x(),
                    self.ui.window.y() + self.ui.emoji_btn.y(),
                    self.ui.emoji_btn.w(),
                    self.ui.emoji_btn.h(),
                ));
                if let Some(glyph) = crate::emoji::pick_emoji(anchor, initial_query, &self.theme) {
                    let (replace_start, replace_end) = colon_token
                        .map(|(s, e, _)| (s, e))
                        .unwrap_or((sel_start, sel_end));
                    let mut new_text = String::with_capacity(text.len() + glyph.len());
                    new_text.push_str(&text[..replace_start]);
                    new_text.push_str(glyph);
                    new_text.push_str(&text[replace_end..]);
                    let new_cursor = (replace_start + glyph.len()) as i32;
                    self.ui.message.set_value(&new_text);
                    self.ui.message.set_position(new_cursor);
                    self.tabs[self.active].session.draft = new_text;
                    if self.ui.compose_height_changed(&self.theme) {
                        self.ui.layout(
                            &mut self.tabs,
                            self.active,
                            self.peer,
                            self.side,
                            &self.theme,
                        );
                    }
                }
                self.ui.message.take_focus().ok();
                return Ok(());
            }
            Action::TabNumber(n) => {
                if let Some(id) = n
                    .checked_sub(1)
                    .and_then(|i| self.tabs.get(i))
                    .map(|t| t.id)
                {
                    return self.handle(Action::Tab(id));
                }
                return Ok(());
            }
            Action::FindAgain(forward) => return self.find_again(forward),
            Action::Recall(older, pos) => {
                if self.ui.message.position() != pos || self.ui.message.mark() != pos {
                    return Ok(());
                }
                let current = self.ui.message.value();
                let tab = &mut self.tabs[self.active];
                if let Some(text) = tab.sent.step(older, &current) {
                    // Stay on the first row going up, so the next Up goes on to an older message.
                    let caret = if older {
                        text.find('\n').unwrap_or(text.len())
                    } else {
                        text.len()
                    };
                    self.ui.message.set_value(&text);
                    self.ui.message.set_position(caret as i32);
                    tab.session.draft = text;
                    let result = self.handle(Action::ComposeChanged);
                    // The next Up or Down is for the message after it.
                    self.close_suggest();
                    return result;
                }
                return Ok(());
            }
            Action::JumpAttention => {
                let candidates: Vec<AttentionCandidate> = self
                    .tabs
                    .iter()
                    .map(|t| AttentionCandidate {
                        tab_id: t.id,
                        pending_orch_perms: t
                            .session
                            .orchestrator
                            .as_ref()
                            .map_or(0, |o| o.pending_permissions().len()),
                        pending_main_perms: t.session.pending_main_perms.len(),
                        unread: t.unread,
                    })
                    .collect();
                if let Some(target) = next_attention_target(&candidates, self.active) {
                    self.select(target.tab_index);
                    if target.has_pending_perm {
                        self.ui.inspector_open = true;
                        self.ui.inspector.set_active_tab(InspectorTab::Status);
                    }
                    self.refresh();
                }
                return Ok(());
            }
            Action::Event(id, ev) => {
                self.event(id, ev);
                return Ok(());
            }
            Action::Resize => {
                self.refresh();
                return Ok(());
            }
            Action::ComposeChanged => {
                if self.ui.compose_height_changed(&self.theme) {
                    self.ui.layout(
                        &mut self.tabs,
                        self.active,
                        self.peer,
                        self.side,
                        &self.theme,
                    );
                }
                self.update_suggest();
                return Ok(());
            }
            Action::ComposeResize(my, done) => {
                if self.ui.resize_compose(my, done, &self.theme) || done {
                    self.ui.layout(
                        &mut self.tabs,
                        self.active,
                        self.peer,
                        self.side,
                        &self.theme,
                    );
                }
                return Ok(());
            }
            Action::ComposeReset => {
                self.ui.reset_compose_height();
                self.ui.layout(
                    &mut self.tabs,
                    self.active,
                    self.peer,
                    self.side,
                    &self.theme,
                );
                return Ok(());
            }
            Action::ToggleEditMode => {
                self.ui.toggle_edit_mode();
                self.ui.layout(
                    &mut self.tabs,
                    self.active,
                    self.peer,
                    self.side,
                    &self.theme,
                );
                return Ok(());
            }
            Action::FilterKey(Key::Escape) => {
                self.ui.filter.set_value("");
                self.filter(true);
                self.ui.message.take_focus().ok();
                return Ok(());
            }
            Action::FilterKey(key @ (Key::Up | Key::Down)) => {
                self.ui.nav.filter_target(key);
                return Ok(());
            }
            Action::Filter => {
                self.filter(true);
                return Ok(());
            }
            Action::History(items) => {
                self.history = items;
                self.history_read = true;
                self.filter(true);
                return Ok(());
            }
            Action::ChangesLoaded(tab_id, gen, snap) => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                    self.tabs[idx].changes_running = false;
                    if self.tabs[idx].changes_gen == gen {
                        self.tabs[idx].changes_snapshot = Some(snap.clone());
                        if idx == self.active {
                            self.ui.inspector.set_changes(&snap);
                        }
                    }
                }
                return Ok(());
            }
            Action::Committed {
                tab_id,
                cwd,
                message,
                result,
            } => return self.committed(tab_id, &cwd, &message, result),
            Action::Pushed {
                tab_id,
                cwd,
                result,
            } => return self.pushed(tab_id, &cwd, result),
            Action::ToggleInspector => {
                self.ui.inspector_open = !self.ui.inspector_open;
                self.refresh();
                return Ok(());
            }
            Action::OpenTeams => {
                self.open_teams_dialog();
                return Ok(());
            }
            Action::SelectTeam(slug) => {
                self.select_team(&slug);
                self.refresh();
                return Ok(());
            }
            Action::InspectorCmd(cmd) => return self.inspector_command(cmd),
            _ => {}
        }
        if let Action::Tab(id) = a {
            if self.tabs[self.active].id == id {
                return Ok(());
            }
        }
        if let Action::ModelEffort(model, effort) = a {
            self.ui.set_model_value(&model);
            let s = &mut self.tabs[self.active].session;
            let model_res = s.set_model(&model);
            let effort_res = if model_res.is_ok() {
                s.set_effort(&effort)
            } else {
                Ok(())
            };
            self.ui.update_efforts(s);
            model_res?;
            effort_res?;
            self.refresh();
            return Ok(());
        }
        if matches!(a, Action::Effort) {
            if let Some(value) = self.ui.effort_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_effort(&value);
                self.ui.update_efforts(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        if matches!(a, Action::Mode) {
            if let Some(value) = self.ui.mode_value().map(str::to_owned) {
                let s = &mut self.tabs[self.active].session;
                let result = s.set_mode(&value);
                self.ui.update_modes(s);
                result?;
                self.refresh();
            }
            return Ok(());
        }
        self.capture()?;
        let i = self.active;
        let tab = &mut self.tabs[i];
        let s = &mut tab.session;
        match a {
            Action::New => {
                self.open(Session::new(&self.cfg));
                self.select(self.tabs.len() - 1);
            }
            Action::Reopen => {
                if let Some(v) = self.closed.pop() {
                    self.open(Session::restore(&v, &self.cfg));
                    self.select(self.tabs.len() - 1);
                }
            }
            Action::Close => self.close_tabs(&[self.tabs[i].id]),
            Action::Next => self.select((i + 1) % self.tabs.len()),
            Action::Previous => self.select((i + self.tabs.len() - 1) % self.tabs.len()),
            Action::Tab(id) => {
                if let Some(j) = self.tabs.iter().position(|t| t.id == id) {
                    self.select(j)
                }
            }
            Action::Navigate(g) => self.navigate(g)?,
            Action::DropFiles(x, y, data) => {
                self.navigate(Gesture::Files(self.ui.nav.target(x, y), data))?
            }
            Action::FilterKey(key) => {
                if let Some(target) = self.ui.nav.filter_target(key) {
                    self.navigate(Gesture::Click(target))?;
                }
            }
            Action::TabMenu => {
                let selected = if self.ui.filter.has_focus() {
                    self.ui.nav.filter_target(Key::Enter)
                } else {
                    None
                };
                self.navigate(Gesture::Menu(
                    selected.unwrap_or(Target::Tab(self.tabs[i].id)),
                ))?
            }
            Action::Split => self.toggle_split(),
            Action::MovePane => self.move_pane(),
            Action::Rename => self.rename(&Target::Tab(self.tabs[i].id))?,
            Action::Backend => {
                let Some(name) = self.ui.backend_value().map(str::to_owned) else {
                    return Ok(());
                };
                let name = name.as_str();
                s.switch_backend(name, &self.cfg);
                tab.commands.clear();
                self.ui.load(tab, &self.cfg);
                self.ensure_orchestrator(i);
                let needs_probe = connections::cached_models(&self.cfg, name).is_empty()
                    || (crate::backends::api::is_api_backend(name)
                        && crate::backends::api::endpoint_context_window(name, "", &self.cfg)
                            .is_none());
                if needs_probe && connections::quick_warning(name, &self.cfg).is_none() {
                    let cfg = self.cfg.clone();
                    let backend = name.to_owned();
                    let tx = self.tx;
                    std::thread::spawn(move || {
                        let res = connections::probe(&backend, &cfg);
                        tx.send(Action::ProbeDone(false, res));
                    });
                }
            }
            Action::Agent => {
                if s.live.is_none() {
                    s.agent = self.ui.agent_value();
                }
                self.refresh();
            }
            Action::Effort | Action::Mode => {}
            Action::Send => {
                let cmp_group = if s.broadcast {
                    s.compare_group.clone()
                } else {
                    None
                };
                let targets = if let Some(group) = cmp_group.as_deref() {
                    self.tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group))
                        .map(|(idx, _)| idx)
                        .collect()
                } else {
                    vec![i]
                };
                self.dispatch_prompt_to_targets(&targets)?;
            }
            Action::SendBroadcastSplit => {
                let cmp_group = s.compare_group.clone();
                let targets = if let Some(group) = cmp_group.as_deref() {
                    self.tabs
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.session.compare_group.as_deref() == Some(group))
                        .map(|(idx, _)| idx)
                        .collect()
                } else if let Some(peer_id) = self.peer {
                    if let Some(peer_idx) = self.tabs.iter().position(|t| t.id == peer_id) {
                        if peer_idx != i {
                            vec![i, peer_idx]
                        } else {
                            vec![i]
                        }
                    } else {
                        vec![i]
                    }
                } else {
                    vec![i]
                };
                self.dispatch_prompt_to_targets(&targets)?;
            }
            Action::Compare => {
                self.open_compare_dialog();
            }
            Action::ToggleBroadcast if s.compare_group.is_some() => s.broadcast = !s.broadcast,
            Action::ToggleBroadcast => {}
            Action::RewindToTurn(turn_index) => {
                self.rewind_tab_to_turn(i, turn_index)?;
            }
            Action::Compact if s.compact_command().is_some() => self.compact()?,
            Action::Compact | Action::ContinueInNewChat => self.continue_in_new_chat()?,
            Action::OpenBudget => {
                let eff = s.effective_budget(&self.cfg);
                let cur = inspector::BudgetInputValues {
                    warn_cost_usd: eff.warn_cost_usd,
                    max_cost_usd: eff.max_cost_usd,
                    warn_tokens: eff.warn_tokens,
                    max_tokens: eff.max_tokens,
                };
                if let Some(vals) = inspector::prompt_budget_dialog(&cur, &self.theme) {
                    let tab_id = self.tabs[i].id;
                    self.tabs[i].session.set_budget(
                        vals.warn_cost_usd,
                        vals.max_cost_usd,
                        vals.warn_tokens,
                        vals.max_tokens,
                    );
                    let _ = self.tabs[i]
                        .session
                        .evaluate_budget(&self.cfg, &emitter(self.tx, tab_id));
                }
            }
            Action::OpenSystemPrompt => {
                let backend = s.backend.clone();
                let is_api = crate::backends::api::is_api_backend(&backend);
                let is_live = s.live.is_some();
                let ep_name = if is_api {
                    crate::backends::api::endpoint_name(&self.cfg, &backend)
                } else {
                    backend.clone()
                };
                let title = format!("Context Viewer — {ep_name}");
                let initial_prompt = s.effective_custom_system_prompt(&self.cfg);
                let inheriting_default =
                    is_api && s.system_prompt.is_none() && !initial_prompt.trim().is_empty();
                let backend_note = if is_api {
                    if inheriting_default {
                        "Showing endpoint default — edits apply live to this session (check below to also update the default)."
                    } else {
                        "OpenAI-compatible endpoint: edits apply live on the next turn without restarting."
                    }
                } else if backend == "claude" {
                    if is_live {
                        "Claude Code (--append-system-prompt): restart the agent for changes to take effect."
                    } else {
                        "Claude Code: passed via --append-system-prompt when the session starts."
                    }
                } else if is_live {
                    "CLI backend: custom instructions are sent on turn 1; restart or start a new tab to apply."
                } else {
                    "CLI backend: custom instructions are prepended in <system_prompt> on turn 1."
                };
                let initial_rules = s.effective_include_workspace_rules(&self.cfg);
                let endpoint_default_label = if is_api
                    && crate::backends::api::find_endpoint(&self.cfg, &backend).is_some()
                {
                    Some(format!("Also save as default for \"{ep_name}\" endpoint"))
                } else {
                    None
                };

                let context_entries = self.scan_for_inspector().context.clone();
                let chat_history = self.tabs[i]
                    .log
                    .as_ref()
                    .map(|l| l.text())
                    .unwrap_or_default();

                // Build a lightweight snapshot for live payload preview updates while the modal is open.
                let cfg_snap = self.cfg.clone();
                let preview_tab_snap = self.tabs[i].session.to_snap();
                let preview_orch_block = {
                    let mut dummy = Session::restore(
                        &serde_json::to_value(&preview_tab_snap).unwrap_or(Value::Null),
                        &cfg_snap,
                    );
                    dummy.cwd = self.tabs[i].session.cwd.clone();
                    dummy.backend = backend.clone();
                    dummy.mode = self.tabs[i].session.mode.clone();
                    dummy.agent = self.tabs[i].session.agent.clone();
                    dummy.team = self.tabs[i].session.team.clone();
                    dummy.orch_prompt_block = if let Some(orch) = &self.tabs[i].session.orchestrator
                    {
                        crate::plugin_bridge::format_orchestrator_instructions(
                            &backend,
                            &orch.orchestrator_context(),
                        )
                    } else {
                        self.tabs[i].session.orch_prompt_block.clone()
                    };
                    dummy
                };
                let viewer_res = inspector::context_viewer_dialog(
                    &title,
                    backend_note,
                    &initial_prompt,
                    is_api,
                    initial_rules,
                    endpoint_default_label.as_deref(),
                    &context_entries,
                    inspector::ContextViewerTab::Prompt,
                    move |prompt, inc_rules| {
                        preview_orch_block.preview_model_payload(
                            &cfg_snap,
                            prompt,
                            inc_rules,
                            &chat_history,
                        )
                    },
                    &self.theme,
                );
                if viewer_res.context_edited {
                    self.inspector_scan = None;
                    self.sync_inspector_status();
                }
                if let Some(res) = viewer_res.prompt_change {
                    let applied_live = if res.save_as_endpoint_default && is_api {
                        let mut eps = crate::backends::api::endpoints_from_cfg(&self.cfg);
                        if let Some(ep) = eps.iter_mut().find(|e| e.id == backend) {
                            ep.system_prompt = res.prompt.clone();
                            ep.include_workspace_rules = res.include_workspace_rules;
                            crate::backends::api::save_endpoints_to_cfg(&mut self.cfg, &eps);
                            self.persist()?;
                            self.refresh_worker_connections();
                        }
                        let applied = self.tabs[i]
                            .session
                            .set_system_prompt(&self.cfg, None, None)?;
                        // Also refresh any other live tabs inheriting this endpoint's default.
                        for (idx, t) in self.tabs.iter().enumerate() {
                            if idx != i && t.session.backend == backend {
                                let _ = t.session.sync_live_system_prompt(&self.cfg);
                            }
                        }
                        applied
                    } else {
                        let ep_default = if is_api {
                            crate::backends::api::endpoint_system_prompt(&backend, &self.cfg)
                        } else {
                            String::new()
                        };
                        let prompt_override = if res.prompt == ep_default.trim() {
                            None
                        } else {
                            Some(res.prompt)
                        };
                        self.tabs[i].session.set_system_prompt(
                            &self.cfg,
                            prompt_override,
                            if is_api {
                                Some(res.include_workspace_rules)
                            } else {
                                None
                            },
                        )?
                    };
                    self.inspector_scan = None;
                    if is_live {
                        self.ensure_tab_log(i);
                        let msg = if applied_live {
                            "System prompt updated for the next turn."
                        } else {
                            "System prompt saved — restart the agent or open a new tab for it to take effect."
                        };
                        self.tabs[i].show(&json!({"kind": "note", "text": msg}));
                    }
                }
            }
            Action::Stop if self.ui.nav.cancel_drag() => {}
            Action::Stop if !s.running && self.ui.in_edit_mode() => {
                self.ui.set_edit_mode(false);
            }
            Action::Stop => {
                if let Some(orch) = &s.orchestrator {
                    orch.stop_running("Stopped by you");
                }
                s.interrupt()?;
            }
            Action::ChatMenu => {
                self.chat_menu()?;
                return Ok(());
            }
            Action::MainMenu => {
                self.main_menu();
                return Ok(());
            }
            Action::Restart => {
                s.stop();
                if let Some(orch) = &s.orchestrator {
                    orch.stop_all();
                }
                self.ui.load(tab, &self.cfg);
            }
            Action::Refresh => {
                self.inspector_scan = None;
                scan(self.tx)
            }
            Action::ChooseFolder => {
                let start = PathBuf::from(&s.cwd);
                if let Some(dir) = crate::file_dialog::pick_folder("Working folder", Some(&start)) {
                    s.cwd = dir.to_string_lossy().into();
                    s.attribution.clear();
                    tab.changes_snapshot = None;
                    self.ui.cwd.set_value(&s.cwd);
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                    self.ensure_orchestrator(self.active);
                    self.schedule_changes_refresh(self.active, true);
                }
            }
            Action::Attach => {
                let start = PathBuf::from(&s.cwd);
                for path in crate::file_dialog::pick_files("Attach files", Some(&start)) {
                    if path.is_file() {
                        s.attachments.push(Attachment {
                            path: path.to_string_lossy().into(),
                            name: path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into(),
                            mime: sys::mime_of(&path).into(),
                        });
                    }
                }
            }
            Action::Clear => s.attachments.clear(),
            Action::RemoveAttachment(idx) if idx < s.attachments.len() => {
                s.attachments.remove(idx);
            }
            Action::RemoveAttachment(_) => {}
            Action::RemoveLastAttachment => {
                s.attachments.pop();
            }
            Action::PreviewAttachment(idx) => {
                if let Some(att) = s.attachments.get(idx) {
                    let p = Path::new(&att.path);
                    if matches!(
                        att.mime.as_str(),
                        "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                    ) {
                        let gallery: Vec<String> = s
                            .attachments
                            .iter()
                            .filter(|a| {
                                matches!(
                                    a.mime.as_str(),
                                    "image/png" | "image/jpeg" | "image/gif" | "image/bmp"
                                )
                            })
                            .map(|a| a.path.clone())
                            .collect();
                        preview::show_gallery(p, &gallery)?;
                    } else {
                        sys::reveal(p)?;
                    }
                }
            }
            Action::PasteImage => {
                if let Some((bytes, ext, mime)) = sys::clipboard_image() {
                    let path = sys::save_pasted_image(&bytes, ext)?;
                    let name = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    s.attachments.push(Attachment {
                        path: path.to_string_lossy().into_owned(),
                        name,
                        mime: mime.into(),
                    });
                } else {
                    return Err("No image found on the clipboard".into());
                }
            }
            Action::BackgroundWork => {
                if s.backend == "claude" && s.running {
                    s.task_action("background", "")?;
                } else {
                    return Err("Only a running Claude tab can send work to the background".into());
                }
            }
            Action::Connections => {
                self.inspector_scan = None;
                if connections::dialog(&mut self.cfg) {
                    self.persist()?;
                    self.refresh_worker_connections();
                    for t in &self.tabs {
                        let _ = t.session.sync_live_system_prompt(&self.cfg);
                        let _ = t.session.sync_live_context_config(&self.cfg);
                    }
                    self.ui.load(&self.tabs[self.active], &self.cfg);
                    self.ensure_orchestrator(self.active);
                    self.sync_inspector_status();
                }
            }
            Action::TestConnection => {
                let backend = s.backend.clone();
                let cfg = self.cfg.clone();
                let tx = self.tx;
                std::thread::spawn(move || {
                    let res = connections::probe(&backend, &cfg);
                    tx.send(Action::ProbeDone(true, res));
                });
            }
            Action::ProbeDone(notify_user, res) => {
                let mut changed = false;
                if res.ok && !res.models.is_empty() {
                    connections::store_models(&mut self.cfg, &res.backend, &res.models);
                    changed = true;
                }
                if res.ok && res.context_window.is_some() {
                    connections::store_context_window(
                        &mut self.cfg,
                        &res.backend,
                        &res.context_model,
                        res.context_window,
                    );
                    for t in &self.tabs {
                        if t.session.backend == res.backend {
                            let _ = t.session.sync_live_context_config(&self.cfg);
                        }
                    }
                    changed = true;
                }
                if changed {
                    let _ = self.persist();
                    self.sync_inspector_status();
                }
                if notify_user {
                    if res.ok {
                        let msg = if res.models.is_empty() {
                            res.status
                        } else {
                            format!("{}\n\nLoaded models: {}", res.status, res.models.join(", "))
                        };
                        crate::prompt::message(&msg);
                    } else {
                        let detail = res.warning.unwrap_or_default();
                        crate::prompt::alert(&format!(
                            "{}: {}\n{}",
                            res.backend, res.status, detail
                        ));
                    }
                }
            }
            Action::Plugins => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                self.inspector_scan = None;
                if plugins_ui::dialog(&mut self.cfg, &cwd) {
                    self.persist()?;
                    self.reload_plugins();
                }
            }
            Action::Agents => {
                let s = &self.tabs[self.active].session;
                let (cwd, agent) = (s.cwd.clone(), s.agent.clone());
                // A running agent keeps the definition it was started with.
                let label = s.live.is_none().then_some("Use in this chat");
                let empty = trust::empty_hash(&cwd);
                let trusted = crate::agents_ui::project_counts(&self.cfg, &cwd);
                let out = crate::agents_ui::dialog(
                    &self.cfg,
                    &cwd,
                    &config_dir(),
                    trusted,
                    Some(&agent),
                    label,
                );
                self.inspector_scan = None;
                if out.changed {
                    // Agents the user just saved to the project need no question.
                    if trust::absorb_own_edits(&mut self.cfg, &cwd, empty) {
                        self.persist()?;
                    }
                    self.reload_plugins();
                }
                if let Some(name) = out.chosen {
                    self.ui.set_agent_value(&name);
                    self.tabs[self.active].session.agent = name;
                }
            }
            Action::McpSettings => {
                let cwd = self.tabs[self.active].session.cwd.clone();
                if theme::mcp_settings(&mut self.cfg, &cwd) {
                    self.inspector_scan = None;
                    self.persist()?;
                    self.ensure_orchestrator(self.active);
                }
            }
            Action::Palette => {
                self.open_palette()?;
            }
            Action::Find => {
                if let Some(q) = crate::prompt::input("Find in transcript", &self.query) {
                    self.query = q;
                    find_in(tab.log.as_mut().unwrap(), &self.query, true);
                }
            }
            Action::Save => {
                let path = sys::save_text("feather-code.md", &tab.log.as_ref().unwrap().text())?;
                crate::prompt::message(&format!("Saved {}", path.display()));
            }
            Action::Copy => app::copy(&tab.log.as_ref().unwrap().text()),
            Action::Sidebar => self.side = !self.side,
            Action::FocusFilter => {
                self.side = true;
                self.refresh();
                self.ui.filter.take_focus().ok();
            }
            Action::Settings
            | Action::ToggleTheme
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::ZoomReset => {
                match a {
                    Action::Settings => {
                        let cwd = self.tabs[self.active].session.cwd.clone();
                        if !theme::settings(&mut self.cfg, &cwd) {
                            return Ok(());
                        }
                    }
                    Action::ToggleTheme => {
                        let dark = match self.cfg["appearance"].as_str() {
                            Some("dark") => true,
                            Some("light") => false,
                            _ => theme::system_dark(),
                        };
                        self.cfg["appearance"] = json!(if dark { "light" } else { "dark" });
                    }
                    Action::ZoomIn => {
                        let ui_cur = theme::font_size_from_config(&self.cfg);
                        let ui_next = theme::clamp_font_size(ui_cur + 1);
                        let chat_cur = theme::chat_font_size_from_config(&self.cfg);
                        let mono_cur = theme::mono_font_size_from_config(&self.cfg);
                        self.cfg["font_size"] = json!(ui_next);
                        self.cfg["ui_font_size"] = json!(ui_next);
                        self.cfg["chat_font_size"] =
                            json!(theme::clamp_content_font_size(chat_cur + 1));
                        self.cfg["mono_font_size"] =
                            json!(theme::clamp_content_font_size(mono_cur + 1));
                    }
                    Action::ZoomOut => {
                        let ui_cur = theme::font_size_from_config(&self.cfg);
                        let ui_next = theme::clamp_font_size(ui_cur - 1);
                        let chat_cur = theme::chat_font_size_from_config(&self.cfg);
                        let mono_cur = theme::mono_font_size_from_config(&self.cfg);
                        self.cfg["font_size"] = json!(ui_next);
                        self.cfg["ui_font_size"] = json!(ui_next);
                        self.cfg["chat_font_size"] =
                            json!(theme::clamp_content_font_size(chat_cur - 1));
                        self.cfg["mono_font_size"] =
                            json!(theme::clamp_content_font_size(mono_cur - 1));
                    }
                    Action::ZoomReset => {
                        let def = theme::default_font_size();
                        self.cfg["font_size"] = json!(def);
                        self.cfg["ui_font_size"] = json!(def);
                        self.cfg["chat_font_size"] = json!(def);
                        self.cfg["mono_font_size"] = json!(def);
                    }
                    _ => unreachable!(),
                }
                self.ui.composer_max_width_pct =
                    theme::composer_max_width_pct_from_config(&self.cfg);
                self.ui
                    .set_ctrl_enter(theme::ctrl_enter_sends_from_config(&self.cfg));
                for tab in &self.tabs {
                    if let Some(live) = &tab.session.live {
                        // Only agents that ask this way know it.
                        let value = crate::backends::subagents_in_auto(&self.cfg);
                        let _ = live.set_option("auto_subagents", value);
                    }
                }
                self.persist()?;
                self.ensure_orchestrator(self.active);
                self.restyle(Theme::from_config(&self.cfg));
                return Ok(());
            }
            Action::PickTheme => return self.pick_theme(),
            _ => {}
        }
        self.refresh();
        Ok(())
    }
}
