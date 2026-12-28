//! What a team comes down to while a session runs: who may start whom, as what, and how many at once. `teams.rs` makes
//! one from a team file and the agent definitions that it names.

use crate::agent_catalog::AgentSource;
use std::collections::BTreeSet;

/// Deepest nesting of agents that start agents.
pub const MAX_DEPTH: usize = 8;

/// One agent of the team, which can run several times at once.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkerSlot {
    pub id: String,
    pub label: String,
    /// Which connections and models it may run on.
    pub source: AgentSource,
    /// For [`AgentSource::Connection`] and [`AgentSource::Fixed`].
    pub backend: String,
    /// For [`AgentSource::Fixed`].
    pub model: String,
    pub effort: String,
    /// Ids of the agents it may start.
    pub can_spawn: Vec<String>,
    pub purpose: String,
    /// How many may run at once.
    pub limit: usize,
    pub agent_def: Option<String>,
    /// Shell command that must succeed in the agent's folder before its turn counts as completed.
    pub check_command: String,
    /// How often a failed check sends the agent back to fix it.
    pub check_retries: usize,
}

impl Default for WorkerSlot {
    fn default() -> Self {
        Self {
            id: "worker".into(),
            label: String::new(),
            source: AgentSource::SameConnection,
            backend: String::new(),
            model: String::new(),
            effort: String::new(),
            can_spawn: Vec::new(),
            purpose: String::new(),
            limit: 1,
            agent_def: None,
            check_command: String::new(),
            check_retries: crate::agents::DEFAULT_CHECK_RETRIES,
        }
    }
}

/// The default is no team: nobody can start an agent.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TeamPlan {
    pub name: String,
    /// For the main chat and every agent that may start others.
    pub instructions: String,
    /// Ids of the agents that the main chat may start.
    pub main_can_spawn: Vec<String>,
    pub workers: Vec<WorkerSlot>,
    pub max_depth: usize,
    /// A group chat for the agents that one agent started.
    pub siblings_chat: bool,
    /// One group chat for everyone, the main chat included.
    pub global_chat: bool,
    pub max_cost_usd: Option<f64>,
}

impl TeamPlan {
    pub fn slot(&self, id: &str) -> Option<&WorkerSlot> {
        self.workers.iter().find(|w| w.id == id)
    }

    /// The agents that the main chat (`None`) or the agent in the given slot may start.
    pub fn spawnable(&self, spawner: Option<&str>) -> Vec<&WorkerSlot> {
        let allowed = match spawner {
            None => &self.main_can_spawn,
            Some(id) => match self.slot(id) {
                Some(w) => &w.can_spawn,
                // The team was changed under a running agent; its slot gives it no rights any more.
                None => return Vec::new(),
            },
        };
        self.workers
            .iter()
            .filter(|w| allowed.contains(&w.id))
            .collect()
    }

    /// How many agents can run at once in the whole session.
    pub fn capacity(&self) -> usize {
        self.workers.iter().map(|w| w.limit).sum()
    }

    /// How deep agents can start agents: the longest chain, or [`MAX_DEPTH`] if there is a circle.
    pub fn deepest(&self) -> usize {
        // Everyone who can be there at each depth. In a circle that never ends.
        let mut level: BTreeSet<&str> = self.main_can_spawn.iter().map(String::as_str).collect();
        for depth in 0..MAX_DEPTH {
            if level.is_empty() {
                return depth;
            }
            level = level
                .into_iter()
                .filter_map(|id| self.slot(id))
                .flat_map(|w| w.can_spawn.iter().map(String::as_str))
                .collect();
        }
        MAX_DEPTH
    }

    /// A team of one agent on the connection of whoever starts it, which starts nobody.
    #[cfg(test)]
    pub fn of_one(limit: usize) -> Self {
        Self::of(vec![WorkerSlot {
            label: "Worker".into(),
            limit,
            ..Default::default()
        }])
    }

    /// The main chat may start all of `workers`. They start whom they list.
    #[cfg(test)]
    pub fn of(workers: Vec<WorkerSlot>) -> Self {
        let mut plan = Self {
            name: "Test".into(),
            main_can_spawn: workers.iter().map(|w| w.id.clone()).collect(),
            workers,
            ..Default::default()
        };
        plan.max_depth = plan.deepest();
        plan
    }

    /// One more agent that the main chat may start.
    #[cfg(test)]
    pub fn add(&mut self, slot: WorkerSlot) {
        self.main_can_spawn.push(slot.id.clone());
        self.workers.push(slot);
        self.max_depth = self.max_depth.max(1);
    }

    /// Everyone may start everyone, down to `depth`.
    #[cfg(test)]
    pub fn open(mut self, depth: usize) -> Self {
        let ids: Vec<String> = self.workers.iter().map(|w| w.id.clone()).collect();
        for w in &mut self.workers {
            w.can_spawn = ids.clone();
        }
        self.max_depth = depth;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(id: &str, starts: &[&str]) -> WorkerSlot {
        WorkerSlot {
            id: id.into(),
            can_spawn: starts.iter().map(|s| s.to_string()).collect(),
            limit: 2,
            ..Default::default()
        }
    }

    #[test]
    fn the_lists_decide_who_starts_whom_and_how_deep_it_goes() {
        let mut plan = TeamPlan::of(vec![
            slot("lead", &["coder"]),
            slot("coder", &["reviewer"]),
            slot("reviewer", &[]),
        ]);
        plan.main_can_spawn = vec!["lead".into()];
        let ids = |p: &TeamPlan, who: Option<&str>| -> Vec<String> {
            p.spawnable(who).iter().map(|w| w.id.clone()).collect()
        };
        assert_eq!(ids(&plan, None), ["lead"]);
        assert_eq!(ids(&plan, Some("lead")), ["coder"]);
        assert!(ids(&plan, Some("reviewer")).is_empty());
        assert!(ids(&plan, Some("gone")).is_empty());
        assert_eq!((plan.deepest(), plan.capacity()), (3, 6));

        plan.workers[2].can_spawn = vec!["reviewer".into()];
        assert_eq!(plan.deepest(), MAX_DEPTH);
        assert_eq!(TeamPlan::default().deepest(), 0);
    }

    #[test]
    fn a_large_team_is_measured_quickly() {
        let ids: Vec<String> = (0..60).map(|i| format!("a{i}")).collect();
        let all: Vec<&str> = ids.iter().map(String::as_str).collect();
        // Everyone starts everyone after them, which makes far more paths than one could walk.
        let plan = TeamPlan::of((0..60).map(|i| slot(&ids[i], &all[i + 1..])).collect());
        assert_eq!(plan.max_depth, MAX_DEPTH);
        let everyone = TeamPlan::of(ids.iter().map(|id| slot(id, &all)).collect());
        assert_eq!(everyone.max_depth, MAX_DEPTH);
    }
}
