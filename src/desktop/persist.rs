//! Saves tab state, and reads the window's fields back into the session.
use super::*;

impl Desktop {
    pub(crate) fn save_state(&mut self) -> Result<(), String> {
        self.sync_draft();
        let tabs: Vec<_> = self.tabs.iter().map(|t| t.session.snapshot()).collect();
        let peer = self
            .peer
            .and_then(|id| self.tabs.iter().position(|t| t.id == id));
        let state = json!({"v":1,"peer":peer,"rightActive":self.ui.right==Some(self.tabs[self.active].id),"panes":[{"active":self.active,"tabs":tabs}],"closed":self.closed,"sidebar":self.side,"inspector":self.ui.inspector_open});
        self.store.save_state(&state)
    }

    pub(crate) fn capture(&mut self) -> Result<(), String> {
        self.sync_draft();
        let tab = &mut self.tabs[self.active];
        let s = &mut tab.session;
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
