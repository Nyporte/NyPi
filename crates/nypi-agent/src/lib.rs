//! NyPi agent kernel: the turn loop, tool trait, gates and observers, and steering/follow-up
//! queues. Mirrors Pi's `@earendil-works/pi-agent-core`.

pub mod agent;
pub mod events;
pub mod focus;
pub mod tool;
pub mod validate;

pub use agent::{Agent, AgentConfig, AgentHandle, MessageQueue, QueueMode, RunScope, TurnHooks, TurnUpdate};
pub use events::{AgentEvent, EventSink};
pub use focus::Focus;
pub use tool::{Block, ExecutionMode, Tool, ToolContext, ToolGate, ToolObserver, ToolOutput};
