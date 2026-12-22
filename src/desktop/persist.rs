//! Saves tab state and drafts, and reads the message box back into the session.
use super::*;

impl Desktop {
    pub(super) fn keep_draft(&mut self) {
        store_draft(&mut self.tabs, self.composer_tab, self.ui.message.value());
    }

    pub(crate) fn save_state(&mut self) -> Result<(), String> {
        self.tabs[self.active].session.draft = self.ui.message.value();
        let tabs: Vec<_> = self.tabs.iter().map(|t| t.session.snapshot()).collect();
        let peer = self
            .peer
            .and_then(|id| self.tabs.iter().position(|t| t.id == id));
        let state = json!({"v":1,"peer":peer,"rightActive":self.ui.right==Some(self.tabs[self.active].id),"panes":[{"active":self.active,"tabs":tabs}],"closed":self.closed,"sidebar":self.side,"inspector":self.ui.inspector_open});
        self.store.save_state(&state)
    }

    pub(crate) fn capture(&mut self) -> Result<(), String> {
        let tab = &mut self.tabs[self.active];
        let s = &mut tab.session;
        s.draft = self.ui.message.value();
        if s.live.is_none() {
            s.cwd = self.ui.cwd.value();
            s.agent = self
                .ui
                .agent
                .value()
                .filter(|v| v != "Default agent")
                .unwrap_or_default();
        }
        let model = self.ui.model.value().unwrap_or_default();
        let model = if model == "Default" { "" } else { model.trim() };
        if s.model != model {
            s.set_model(model)?;
            s.set_effort("")?;
            self.ui.update_efforts(s);
        }
        if let Some(mode) = self.ui.mode_value().map(str::to_owned) {
            if s.mode != mode {
                s.set_mode(&mode)?;
            }
        }
        Ok(())
    }
}
