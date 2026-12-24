//! Durable conversations: SQLite store, versioned migrations, WAL.
//!
//! One database file holds both sessions and memory (zerith-memory owns its
//! own tables in the same file). Durability rule from the spec: a message the
//! user already saw is committed in the same transaction that closes it;
//! streaming deltas are never written one row each.

pub mod checkpoints;
pub mod events;
pub mod folders;
pub mod migrations;
pub mod names;
pub mod ops;
pub mod plan;
pub mod schedules;
pub mod store;
pub mod tasks;
pub mod types;
pub mod usage;

pub use events::{Event, TurnEnd, TurnSummary};
pub use folders::Folder;
pub use ops::{MessageHit, SessionFilter};
pub use plan::{NewTask, Task, TaskState};
pub use schedules::{CronExpr, NewSchedule, Schedule};
pub use store::{ActiveTurn, ActiveTurnLease, Rewritten, Store};
pub use tasks::{Todo, TodoPatch, TodoStatus};
pub use types::{Message, NewMessage, Role, Session, SessionSource};
pub use usage::{
    AccountWindowStats, ModelUsageStats, NewUsageRecord, SessionUsageTotals, UsageCostRow,
    UsageSummary,
};
