//! The state folders: where a session sits when the list is grouped by state.

use super::groups::live_tier;
use super::{Instance, StageMark, Status};

/// What a session means for the user right now. Derived from the Attention tier, so the folders and
/// the Attention sort never disagree. Archiving is the user's own and sets no state: an archived
/// session keeps the state it has and shows in the Archived section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentState {
    Problem,
    NeedsYou,
    Working,
    Watching,
    WaitingOnOthers,
    WaitingForReview,
    InReview,
    RollingOut,
    OnHold,
    Done,
}

impl AgentState {
    /// The folders, most urgent first.
    pub const ALL: [AgentState; 10] = [
        AgentState::Problem,
        AgentState::NeedsYou,
        AgentState::Working,
        AgentState::Watching,
        AgentState::WaitingOnOthers,
        AgentState::WaitingForReview,
        AgentState::InReview,
        AgentState::RollingOut,
        AgentState::OnHold,
        AgentState::Done,
    ];

    /// Folder name, also the folder's group path.
    pub fn label(self) -> &'static str {
        match self {
            AgentState::Problem => "Problem",
            AgentState::NeedsYou => "Needs you",
            AgentState::Working => "Working",
            AgentState::Watching => "Watching",
            AgentState::WaitingOnOthers => "Waiting on others",
            AgentState::WaitingForReview => "Waiting for review",
            AgentState::InReview => "In review",
            AgentState::RollingOut => "Rolling out",
            AgentState::OnHold => "On hold",
            AgentState::Done => "Done",
        }
    }

    /// Spelling accepted by `aoe session state`.
    pub fn cli_name(self) -> &'static str {
        match self {
            AgentState::Problem => "problem",
            AgentState::NeedsYou => "needs-you",
            AgentState::Working => "working",
            AgentState::Watching => "watching",
            AgentState::WaitingOnOthers => "waiting",
            AgentState::WaitingForReview => "waiting-review",
            AgentState::InReview => "in-review",
            AgentState::RollingOut => "rolling-out",
            AgentState::OnHold => "on-hold",
            AgentState::Done => "done",
        }
    }

    /// Whether `aoe session state` may put a session here. The other folders follow what the
    /// session is doing: an error, a running agent, a command it waits on.
    pub fn settable(self) -> bool {
        !matches!(
            self,
            AgentState::Problem | AgentState::Working | AgentState::Watching
        )
    }

    pub fn parse(name: &str) -> Option<AgentState> {
        Self::ALL.into_iter().find(|s| s.cli_name() == name)
    }
}

impl Instance {
    pub fn agent_state(&self) -> AgentState {
        if self.pane_dead_observed {
            return AgentState::Done;
        }
        match live_tier(self) {
            1 => AgentState::Problem,
            0 | 2 | 3 => AgentState::NeedsYou,
            4 => AgentState::WaitingOnOthers,
            5 => match self.stage_mark {
                Some(StageMark::InReview) => AgentState::InReview,
                Some(StageMark::RollingOut) => AgentState::RollingOut,
                _ => AgentState::WaitingForReview,
            },
            6 => AgentState::Watching,
            7 | 9 => AgentState::Working,
            8 if self.stage_mark == Some(StageMark::OnHold)
                && matches!(self.status, Status::Idle | Status::Unknown) =>
            {
                AgentState::OnHold
            }
            _ => AgentState::Done,
        }
    }

    /// Put the session in a folder by setting the mark that places it there. The mark ends when the
    /// agent is prompted or works again, except a hold. Archive and snooze stay as the user left them.
    pub fn set_agent_state(&mut self, state: AgentState) -> Result<(), String> {
        match state {
            AgentState::NeedsYou => self.stop_waiting_on_others(),
            AgentState::WaitingOnOthers => self.wait_on_others(),
            AgentState::WaitingForReview => self.wait_for_review(),
            AgentState::InReview => self.mark_stage(StageMark::InReview),
            AgentState::RollingOut => self.mark_stage(StageMark::RollingOut),
            AgentState::OnHold => self.mark_stage(StageMark::OnHold),
            AgentState::Done => self.mark_done(),
            AgentState::Problem | AgentState::Working | AgentState::Watching => {
                return Err(format!(
                    "{} follows what the session is doing and cannot be set by hand",
                    state.cli_name()
                ))
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Status;

    fn session(status: Status) -> Instance {
        let mut inst = Instance::new("t", "/tmp/p");
        inst.status = status;
        inst
    }

    #[test]
    fn status_and_marks_pick_the_folder() {
        use AgentState::*;
        let mut waiting = session(Status::Idle);
        waiting.wait_on_others();
        let mut review = session(Status::Unknown);
        review.wait_for_review();
        let mut reviewing = session(Status::Idle);
        reviewing.mark_stage(StageMark::InReview);
        let mut rolling = session(Status::Idle);
        rolling.mark_stage(StageMark::RollingOut);
        let mut held = session(Status::Idle);
        held.mark_stage(StageMark::OnHold);
        let mut held_but_stopped = session(Status::Stopped);
        held_but_stopped.mark_stage(StageMark::OnHold);
        let mut marked_but_working = session(Status::Running);
        marked_but_working.wait_on_others();
        let mut watching = session(Status::Idle);
        watching.waiting_on_background = true;
        let mut archived = session(Status::Idle);
        archived.archive();
        let mut snoozed = session(Status::Idle);
        snoozed.snooze(30);
        let mut dead = session(Status::Idle);
        dead.pane_dead_observed = true;
        let mut finished = session(Status::Idle);
        finished.mark_done();
        let mut finished_but_working = session(Status::Running);
        finished_but_working.mark_done();

        let cases = [
            (session(Status::Idle), NeedsYou),
            (session(Status::Waiting), NeedsYou),
            (session(Status::Error), Problem),
            (session(Status::Unknown), NeedsYou),
            (waiting, WaitingOnOthers),
            (review, WaitingForReview),
            (reviewing, InReview),
            (rolling, RollingOut),
            (held, OnHold),
            (held_but_stopped, Done),
            (marked_but_working, Working),
            (watching, Watching),
            (session(Status::Running), Working),
            (session(Status::Starting), Working),
            (session(Status::Stopped), Done),
            (finished, Done),
            (finished_but_working, Working),
            (archived, NeedsYou),
            (snoozed, NeedsYou),
            (dead, Done),
        ];
        for (inst, want) in cases {
            assert_eq!(inst.agent_state(), want, "{:?} {}", inst.status, inst.title);
        }
    }

    #[test]
    fn setting_a_state_moves_the_session_and_detected_ones_are_refused() {
        use AgentState::*;
        let mut inst = session(Status::Idle);
        for state in [
            WaitingOnOthers,
            WaitingForReview,
            InReview,
            RollingOut,
            OnHold,
            Done,
            NeedsYou,
            Done,
            WaitingOnOthers,
        ] {
            inst.set_agent_state(state).unwrap();
            assert_eq!(inst.agent_state(), state);
            assert!(!inst.is_archived(), "{state:?} must not archive");
        }
        for detected in [Problem, Working, Watching] {
            assert!(inst.set_agent_state(detected).is_err(), "{detected:?}");
        }
        assert_eq!(inst.agent_state(), WaitingOnOthers);

        inst.archive();
        inst.set_agent_state(Done).unwrap();
        assert!(
            inst.is_archived() && inst.is_marked_done(),
            "the user's archive stays"
        );
    }

    #[test]
    fn cli_names_round_trip() {
        for state in AgentState::ALL {
            assert_eq!(AgentState::parse(state.cli_name()), Some(state));
        }
        assert_eq!(AgentState::ALL.iter().filter(|s| s.settable()).count(), 7);
        assert_eq!(AgentState::parse("nonsense"), None);
    }
}
