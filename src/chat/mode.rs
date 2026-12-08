use super::{ChatRequest, Message};

// OpenCode's built-in Plan agent supplies selected instructions in the initial
// system prompt, then announces agent changes as user-role <system-update>s.
const PLAN_SELECTED_PREFIX: &str = concat!(
    "You are in Plan mode. Discuss the plan with the user directly in the conversation. ",
    "Do not create or update plan files unless the user explicitly asks you to; ",
    "when they do, write them only in:\n"
);
const PLAN_SELECTED_SUFFIX: &str = concat!(
    "\n\nDo not modify any other files or ask a subagent to do so.\n\n",
    "You remain in Plan mode until the user switches agents. ",
    "If the user asks you to implement changes, do not do so. ",
    "Tell them they need to switch agents."
);
const PLAN_UNSELECTED: &str = concat!(
    "You are no longer the Plan agent, so you are NO LONGER in Plan mode. ",
    "The previous Plan restrictions no longer apply. ",
    "Any Plan mode instructions from earlier in this conversation are no longer active."
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionMode {
    Build,
    Plan,
}

impl ExecutionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Build => "build",
            Self::Plan => "plan",
        }
    }
}

impl Message {
    pub(crate) fn mode_update(&self) -> Option<ExecutionMode> {
        if self.role != "user" {
            return None;
        }
        let text = self.text().replace("\r\n", "\n");
        let body = text
            .trim()
            .strip_prefix("<system-update>")?
            .strip_suffix("</system-update>")?
            .trim();
        if body == PLAN_UNSELECTED {
            return Some(ExecutionMode::Build);
        }
        selected_plan(body).then_some(ExecutionMode::Plan)
    }
}

fn selected_plan(instructions: &str) -> bool {
    instructions
        .strip_prefix(PLAN_SELECTED_PREFIX)
        .and_then(|text| text.strip_suffix(PLAN_SELECTED_SUFFIX))
        .is_some_and(|directory| !directory.trim().is_empty() && !directory.contains('\n'))
}

fn initial_plan(message: &Message) -> bool {
    if !matches!(message.role.as_str(), "system" | "developer") {
        return false;
    }
    let text = message.text().replace("\r\n", "\n");
    text.match_indices(PLAN_SELECTED_PREFIX).any(|(start, _)| {
        if start != 0 && !text[..start].ends_with("\n\n") {
            return false;
        }
        let instructions = &text[start..];
        let Some(end) = instructions.find(PLAN_SELECTED_SUFFIX) else {
            return false;
        };
        let end = end + PLAN_SELECTED_SUFFIX.len();
        (instructions[end..].is_empty() || instructions[end..].starts_with('\n'))
            && selected_plan(&instructions[..end])
    })
}

impl ChatRequest {
    pub fn execution_mode(&self) -> ExecutionMode {
        self.messages
            .iter()
            .rev()
            .find_map(Message::mode_update)
            .unwrap_or_else(|| {
                if self.messages.iter().any(initial_plan) {
                    ExecutionMode::Plan
                } else {
                    ExecutionMode::Build
                }
            })
    }
}
