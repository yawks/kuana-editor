//! Agent sessions: Kuana's UI for coding agents (Claude, Codex, Gemini CLI,
//! GitHub Copilot… over ACP, and Kuana's own agent), see `plans/ai.md`.

pub mod checkpoints;
mod discovery;
pub mod connect;
pub mod history;
pub mod kuana_agent;
pub mod mcp;
pub mod mentions;
mod model_preferences;
mod opencode;
pub mod prompts;
mod project_icons;
pub mod session;
pub mod sidebar;
pub mod store;
pub mod terminals;
pub mod transcript;
pub mod view;
pub mod worktree;
